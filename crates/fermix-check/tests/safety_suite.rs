use fermix_check::{
    Arg, ArgMode, BinOp, Capability, CmpOp, ContractTerm, ContractVerdict, DiagnosticCode, Expr,
    FieldDef, FnAbi, FnDef, Literal, Module, Param, ParamMode, Place, Predicate, Span, Stmt,
    StructDef, Type, UnOp, WhereClause, check_module,
};

fn sp(line: usize, col: usize) -> Span {
    Span::new("test.fmx", col.saturating_sub(1), col + 3, line, col)
}

fn lit_i32(v: i32, line: usize) -> Expr {
    Expr::Lit {
        lit: Literal::I32(v),
        span: sp(line, 5),
    }
}

fn lit_usize(v: usize, line: usize) -> Expr {
    Expr::Lit {
        lit: Literal::Usize(v),
        span: sp(line, 5),
    }
}

fn lit_str(s: &str, line: usize) -> Expr {
    Expr::Lit {
        lit: Literal::Str(s.to_string()),
        span: sp(line, 5),
    }
}

fn var(name: &str, line: usize, col: usize) -> Expr {
    Expr::Place(Place::var(name, sp(line, col)))
}

// ============================================================================
// 1. Mutable Value Semantics & Local Borrow Checking
// ============================================================================

#[test]
fn compile_fail_struct_bare_ref() {
    let module = Module {
        name: "bad_struct".into(),
        structs: vec![StructDef {
            name: "Holder".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "id".into(),
                    ty: Type::I32,
                    span: sp(2, 5),
                },
                FieldDef {
                    name: "borrowed".into(),
                    ty: Type::BorrowedRef {
                        mutable: false,
                        inner: Box::new(Type::I32),
                    },
                    span: sp(3, 5),
                },
                FieldDef {
                    name: "nested_ref".into(),
                    ty: Type::Slice(Box::new(Type::BorrowedRef {
                        mutable: true,
                        inner: Box::new(Type::I64),
                    })),
                    span: sp(4, 5),
                },
            ],
            span: sp(1, 1),
        }],
        functions: vec![],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(report.error_count(), 2);
    assert!(report.has_error(DiagnosticCode::E1001StructBareRef));
}

#[test]
fn compile_fail_use_after_move_sink() {
    let module = Module {
        name: "uam".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "consume".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "v".into(),
                    mode: ParamMode::Sink,
                    ty: Type::Str,
                    span: sp(1, 12),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Str,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "msg".into(),
                        mutable: false,
                        ty: Some(Type::Str),
                        value: lit_str("hello", 3),
                        span: sp(3, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "consume".into(),
                            args: vec![Arg {
                                mode: ArgMode::Sink,
                                expr: var("msg", 4, 18),
                                span: sp(4, 13),
                            }],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                    // Use after move!
                    Stmt::Return {
                        value: Some(var("msg", 5, 12)),
                        span: sp(5, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1002UseAfterMove));
    assert!(!report.diagnostics[0].related.is_empty());
}

#[test]
fn compile_fail_use_after_move_in_if_branch() {
    let module = Module {
        name: "branch_move".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "drop_str".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "s".into(),
                    mode: ParamMode::Sink,
                    ty: Type::Str,
                    span: sp(1, 1),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "test".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "flag".into(),
                    mode: ParamMode::Let,
                    ty: Type::Bool,
                    span: sp(2, 10),
                }],
                ret_ty: Type::Str,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "s".into(),
                        mutable: false,
                        ty: Some(Type::Str),
                        value: lit_str("fermix", 3),
                        span: sp(3, 5),
                    },
                    Stmt::If {
                        cond: var("flag", 4, 8),
                        then_branch: vec![Stmt::Expr {
                            expr: Expr::Call {
                                callee: "drop_str".into(),
                                args: vec![Arg {
                                    mode: ArgMode::Sink,
                                    expr: var("s", 5, 18),
                                    span: sp(5, 18),
                                }],
                                span: sp(5, 9),
                            },
                            span: sp(5, 9),
                        }],
                        else_branch: vec![],
                        span: sp(4, 5),
                    },
                    // `s` was moved in `then` branch, so using it after `if` must be rejected.
                    Stmt::Return {
                        value: Some(var("s", 7, 12)),
                        span: sp(7, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1002UseAfterMove));
}

#[test]
fn pass_reinit_after_sink() {
    let module = Module {
        name: "reinit".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "consume".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "s".into(),
                    mode: ParamMode::Sink,
                    ty: Type::Str,
                    span: sp(1, 1),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Str,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "s".into(),
                        mutable: true,
                        ty: Some(Type::Str),
                        value: lit_str("first", 3),
                        span: sp(3, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "consume".into(),
                            args: vec![Arg {
                                mode: ArgMode::Sink,
                                expr: var("s", 4, 18),
                                span: sp(4, 18),
                            }],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                    // Re-initializing `s` restores ownership.
                    Stmt::Assign {
                        place: Place::var("s", sp(5, 5)),
                        value: lit_str("second", 5),
                        span: sp(5, 5),
                    },
                    Stmt::Return {
                        value: Some(var("s", 6, 12)),
                        span: sp(6, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors: {}",
        report.render_human(None)
    );
}

#[test]
fn compile_fail_double_inout_aliasing() {
    let module = Module {
        name: "alias_swap".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "swap".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I32,
                        span: sp(1, 9),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I32,
                        span: sp(1, 22),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: Some(Type::I32),
                        value: lit_i32(10, 3),
                        span: sp(3, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "swap".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 4, 16),
                                    span: sp(4, 10),
                                },
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 4, 25),
                                    span: sp(4, 19),
                                },
                            ],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1003AliasingViolation));
}

#[test]
fn compile_fail_inout_and_let_aliasing() {
    let module = Module {
        name: "alias_mixed".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "add_into".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "dst".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I32,
                        span: sp(1, 1),
                    },
                    Param {
                        name: "src".into(),
                        mode: ParamMode::Let,
                        ty: Type::I32,
                        span: sp(1, 15),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: Some(Type::I32),
                        value: lit_i32(7, 3),
                        span: sp(3, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "add_into".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 4, 20),
                                    span: sp(4, 14),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("x", 4, 23),
                                    span: sp(4, 23),
                                },
                            ],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1003AliasingViolation));
}

#[test]
fn pass_disjoint_struct_fields_inout_and_fail_overlapping() {
    let point_struct = StructDef {
        name: "Point".into(),
        is_resilient: false,
        fields: vec![
            FieldDef {
                name: "x".into(),
                ty: Type::I32,
                span: sp(1, 1),
            },
            FieldDef {
                name: "y".into(),
                ty: Type::I32,
                span: sp(1, 10),
            },
        ],
        span: sp(1, 1),
    };

    let swap_fn = FnDef {
        name: "swap".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "a".into(),
                mode: ParamMode::Inout,
                ty: Type::I32,
                span: sp(2, 1),
            },
            Param {
                name: "b".into(),
                mode: ParamMode::Inout,
                ty: Type::I32,
                span: sp(2, 10),
            },
        ],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: None,
        span: sp(2, 1),
    };

    // Disjoint fields `p.x` and `p.y` must PASS.
    let ok_module = Module {
        name: "disjoint".into(),
        structs: vec![point_struct.clone()],
        functions: vec![
            swap_fn.clone(),
            FnDef {
                name: "ok".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "p".into(),
                    mode: ParamMode::Inout,
                    ty: Type::Struct("Point".into()),
                    span: sp(3, 10),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Expr {
                    expr: Expr::Call {
                        callee: "swap".into(),
                        args: vec![
                            Arg {
                                mode: ArgMode::Inout,
                                expr: Expr::Place(Place::field("p", "x", sp(4, 10))),
                                span: sp(4, 10),
                            },
                            Arg {
                                mode: ArgMode::Inout,
                                expr: Expr::Place(Place::field("p", "y", sp(4, 20))),
                                span: sp(4, 20),
                            },
                        ],
                        span: sp(4, 5),
                    },
                    span: sp(4, 5),
                }]),
                span: sp(3, 1),
            },
        ],
    };
    let ok_report = check_module(&ok_module);
    assert!(
        ok_report.is_ok(),
        "unexpected errors: {}",
        ok_report.render_human(None)
    );

    // Overlapping `p` and `p.x` must FAIL with E1003.
    let bad_module = Module {
        name: "overlap".into(),
        structs: vec![point_struct],
        functions: vec![
            FnDef {
                name: "touch".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "p".into(),
                        mode: ParamMode::Inout,
                        ty: Type::Struct("Point".into()),
                        span: sp(2, 1),
                    },
                    Param {
                        name: "x".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I32,
                        span: sp(2, 10),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(2, 1),
            },
            FnDef {
                name: "bad".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "p".into(),
                    mode: ParamMode::Inout,
                    ty: Type::Struct("Point".into()),
                    span: sp(3, 10),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Expr {
                    expr: Expr::Call {
                        callee: "touch".into(),
                        args: vec![
                            Arg {
                                mode: ArgMode::Inout,
                                expr: Expr::Place(Place::var("p", sp(4, 11))),
                                span: sp(4, 11),
                            },
                            Arg {
                                mode: ArgMode::Inout,
                                expr: Expr::Place(Place::field("p", "x", sp(4, 18))),
                                span: sp(4, 18),
                            },
                        ],
                        span: sp(4, 5),
                    },
                    span: sp(4, 5),
                }]),
                span: sp(3, 1),
            },
        ],
    };
    let bad_report = check_module(&bad_module);
    assert!(!bad_report.is_ok());
    assert!(bad_report.has_error(DiagnosticCode::E1003AliasingViolation));
}

#[test]
fn compile_fail_inout_escapes() {
    let module = Module {
        name: "inout_escape".into(),
        structs: vec![],
        functions: vec![
            // Escape 1: returning `&inout i32`
            FnDef {
                name: "escape_ret".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "x".into(),
                    mode: ParamMode::Inout,
                    ty: Type::I32,
                    span: sp(1, 15),
                }],
                ret_ty: Type::BorrowedRef {
                    mutable: true,
                    inner: Box::new(Type::I32),
                },
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::BorrowInout {
                        place: Place::var("x", sp(2, 18)),
                        span: sp(2, 12),
                    }),
                    span: sp(2, 5),
                }]),
                span: sp(1, 1),
            },
            // Escape 2: binding `&inout x` to a local `let` variable
            FnDef {
                name: "escape_let".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "x".into(),
                    mode: ParamMode::Inout,
                    ty: Type::I32,
                    span: sp(5, 15),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    value: Expr::BorrowInout {
                        place: Place::var("x", sp(6, 20)),
                        span: sp(6, 13),
                    },
                    span: sp(6, 5),
                }]),
                span: sp(5, 1),
            },
            // Escape 3: passing `inout` param to `sink`
            FnDef {
                name: "consume".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "v".into(),
                    mode: ParamMode::Sink,
                    ty: Type::I32,
                    span: sp(9, 12),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(9, 1),
            },
            FnDef {
                name: "escape_sink".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "x".into(),
                    mode: ParamMode::Inout,
                    ty: Type::I32,
                    span: sp(10, 16),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Expr {
                    expr: Expr::Call {
                        callee: "consume".into(),
                        args: vec![Arg {
                            mode: ArgMode::Sink,
                            expr: var("x", 11, 18),
                            span: sp(11, 13),
                        }],
                        span: sp(11, 5),
                    },
                    span: sp(11, 5),
                }]),
                span: sp(10, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    let escape_errors = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E1004InoutEscape)
        .count();
    assert!(
        escape_errors >= 3,
        "expected >=3 E1004 errors, got {escape_errors}"
    );
}

#[test]
fn compile_fail_immutable_inout() {
    let module = Module {
        name: "immut_inout".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "inc".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "x".into(),
                    mode: ParamMode::Inout,
                    ty: Type::I32,
                    span: sp(1, 8),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "x".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: lit_i32(1, 3),
                        span: sp(3, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "inc".into(),
                            args: vec![Arg {
                                mode: ArgMode::Inout,
                                expr: var("x", 4, 15),
                                span: sp(4, 9),
                            }],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1008ImmutableMutation));
}

// ============================================================================
// 2. Explicit Capabilities (`using`) & Fallible Error (`!`) Propagation
// ============================================================================

#[test]
fn compile_fail_missing_capabilities_alloc_and_io() {
    let module = Module {
        name: "caps_fail".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "alloc_buf".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Alloc],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "print_line".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: None,
                span: sp(2, 1),
            },
            // Pure function calls `using alloc` and `using io` without declaring them.
            FnDef {
                name: "pure_caller".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "alloc_buf".into(),
                            args: vec![],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "print_line".into(),
                            args: vec![],
                            span: sp(5, 5),
                        },
                        span: sp(5, 5),
                    },
                ]),
                span: sp(3, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(report.error_count(), 2);
    assert!(report.has_error(DiagnosticCode::E2001MissingCapability));
    let human = report.render_human(None);
    assert!(human.contains("using alloc"));
    assert!(human.contains("using io"));
}

#[test]
fn pass_capability_propagation() {
    let module = Module {
        name: "caps_ok".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "alloc_buf".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Alloc],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "print_line".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: None,
                span: sp(2, 1),
            },
            FnDef {
                name: "app".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Alloc, Capability::Io],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "alloc_buf".into(),
                            args: vec![],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "print_line".into(),
                            args: vec![],
                            span: sp(5, 5),
                        },
                        span: sp(5, 5),
                    },
                ]),
                span: sp(3, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors: {}",
        report.render_human(None)
    );
}

#[test]
fn compile_fail_unhandled_fallible_errors() {
    let fallible_ty = Type::Fallible {
        ok: Box::new(Type::I32),
        err: Box::new(Type::Str),
    };
    let module = Module {
        name: "err_discard".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "read_num".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: fallible_ty.clone(),
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad_discards".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: Some(vec![
                    // 1. Direct statement discard
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "read_num".into(),
                            args: vec![],
                            span: sp(3, 5),
                        },
                        span: sp(3, 5),
                    },
                    // 2. Underscore discard
                    Stmt::Let {
                        name: "_".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Call {
                            callee: "read_num".into(),
                            args: vec![],
                            span: sp(4, 13),
                        },
                        span: sp(4, 5),
                    },
                    // 3. Bound to variable but never handled before scope exit
                    Stmt::Let {
                        name: "ignored".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Call {
                            callee: "read_num".into(),
                            args: vec![],
                            span: sp(5, 19),
                        },
                        span: sp(5, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(report.error_count(), 3);
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E2002UnhandledError)
    );
}

#[test]
fn compile_fail_try_in_non_fallible_and_pass_try_catch() {
    let fallible_ty = Type::Fallible {
        ok: Box::new(Type::I32),
        err: Box::new(Type::Str),
    };
    let read_num = FnDef {
        name: "read_num".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: fallible_ty.clone(),
        using: vec![Capability::Io],
        where_clauses: vec![],
        body: None,
        span: sp(1, 1),
    };

    // Compile-fail: `try` in a non-fallible function
    let bad_mod = Module {
        name: "bad_try".into(),
        structs: vec![],
        functions: vec![
            read_num.clone(),
            FnDef {
                name: "non_fallible".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::I32,
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::Try {
                        expr: Box::new(Expr::Call {
                            callee: "read_num".into(),
                            args: vec![],
                            span: sp(3, 16),
                        }),
                        span: sp(3, 12),
                    }),
                    span: sp(3, 5),
                }]),
                span: sp(2, 1),
            },
        ],
    };
    let bad_report = check_module(&bad_mod);
    assert!(!bad_report.is_ok());
    assert!(bad_report.has_error(DiagnosticCode::E2003InvalidErrorPropagation));

    // Pass: `try` in fallible fn + `catch` in non-fallible fn
    let ok_mod = Module {
        name: "ok_try_catch".into(),
        structs: vec![],
        functions: vec![
            read_num,
            FnDef {
                name: "propagate".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: fallible_ty,
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "v".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::Try {
                            expr: Box::new(Expr::Call {
                                callee: "read_num".into(),
                                args: vec![],
                                span: sp(3, 21),
                            }),
                            span: sp(3, 17),
                        },
                        span: sp(3, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::OkVal {
                            expr: Box::new(var("v", 4, 15)),
                            err_ty: Type::Str,
                            span: sp(4, 12),
                        }),
                        span: sp(4, 5),
                    },
                ]),
                span: sp(2, 1),
            },
            FnDef {
                name: "handle_locally".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::I32,
                using: vec![Capability::Io],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::Catch {
                        expr: Box::new(Expr::Call {
                            callee: "read_num".into(),
                            args: vec![],
                            span: sp(7, 18),
                        }),
                        err_binding: "e".into(),
                        fallback: Box::new(lit_i32(0, 7)),
                        span: sp(7, 12),
                    }),
                    span: sp(7, 5),
                }]),
                span: sp(6, 1),
            },
        ],
    };
    let ok_report = check_module(&ok_mod);
    assert!(
        ok_report.is_ok(),
        "unexpected errors: {}",
        ok_report.render_human(None)
    );
}

// ============================================================================
// 3. `UninitBuf` State Machine & `where` Contract Static Verification
// ============================================================================

#[test]
fn compile_fail_read_and_freeze_uninit_buf() {
    let module = Module {
        name: "uninit_fail".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "bad_buf".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Slice(Box::new(Type::I32)),
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "buf".into(),
                    mutable: true,
                    ty: None,
                    value: Expr::UninitBufNew {
                        elem_ty: Type::I32,
                        len: Some(4),
                        span: sp(2, 19),
                    },
                    span: sp(2, 5),
                },
                // Read from completely uninitialized buffer -> E3001
                Stmt::Let {
                    name: "x".into(),
                    mutable: false,
                    ty: Some(Type::I32),
                    value: Expr::BufRead {
                        target: Place::var("buf", sp(3, 22)),
                        index: Box::new(lit_usize(0, 3)),
                        span: sp(3, 13),
                    },
                    span: sp(3, 5),
                },
                // Write only index 0 -> partially initialized
                Stmt::Expr {
                    expr: Expr::BufWrite {
                        target: Place::var("buf", sp(4, 15)),
                        index: Box::new(lit_usize(0, 4)),
                        value: Box::new(lit_i32(42, 4)),
                        span: sp(4, 5),
                    },
                    span: sp(4, 5),
                },
                // Read index 1 (still uninitialized!) -> E3001
                Stmt::Let {
                    name: "y".into(),
                    mutable: false,
                    ty: Some(Type::I32),
                    value: Expr::BufRead {
                        target: Place::var("buf", sp(5, 22)),
                        index: Box::new(lit_usize(1, 5)),
                        span: sp(5, 13),
                    },
                    span: sp(5, 5),
                },
                // Freeze partially initialized buffer -> E3002
                Stmt::Return {
                    value: Some(Expr::BufFreeze {
                        target: Place::var("buf", sp(6, 23)),
                        span: sp(6, 12),
                    }),
                    span: sp(6, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E3001ReadUninitBuf));
    assert!(report.has_error(DiagnosticCode::E3002FreezeUninitBuf));
    assert_eq!(report.error_count(), 3);
}

#[test]
fn compile_fail_uninit_buf_init_only_in_one_branch() {
    let module = Module {
        name: "branch_uninit".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "maybe_init".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "cond".into(),
                mode: ParamMode::Let,
                ty: Type::Bool,
                span: sp(1, 15),
            }],
            ret_ty: Type::I32,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "buf".into(),
                    mutable: true,
                    ty: None,
                    value: Expr::UninitBufNew {
                        elem_ty: Type::I32,
                        len: Some(2),
                        span: sp(2, 19),
                    },
                    span: sp(2, 5),
                },
                Stmt::If {
                    cond: var("cond", 3, 8),
                    then_branch: vec![Stmt::Expr {
                        expr: Expr::BufFill {
                            target: Place::var("buf", sp(4, 18)),
                            value: Box::new(lit_i32(0, 4)),
                            span: sp(4, 9),
                        },
                        span: sp(4, 9),
                    }],
                    else_branch: vec![],
                    span: sp(3, 5),
                },
                Stmt::Return {
                    value: Some(Expr::BufRead {
                        target: Place::var("buf", sp(6, 21)),
                        index: Box::new(lit_usize(0, 6)),
                        span: sp(6, 12),
                    }),
                    span: sp(6, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E3001ReadUninitBuf));
}

#[test]
fn pass_uninit_buf_transitions_fill_and_elementwise() {
    let module = Module {
        name: "uninit_ok".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "via_fill".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Slice(Box::new(Type::I32)),
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "buf".into(),
                        mutable: true,
                        ty: None,
                        value: Expr::UninitBufNew {
                            elem_ty: Type::I32,
                            len: Some(8),
                            span: sp(2, 19),
                        },
                        span: sp(2, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::BufFill {
                            target: Place::var("buf", sp(3, 14)),
                            value: Box::new(lit_i32(0, 3)),
                            span: sp(3, 5),
                        },
                        span: sp(3, 5),
                    },
                    Stmt::Let {
                        name: "first".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::BufRead {
                            target: Place::var("buf", sp(4, 26)),
                            index: Box::new(lit_usize(0, 4)),
                            span: sp(4, 17),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::BufFreeze {
                            target: Place::var("buf", sp(5, 23)),
                            span: sp(5, 12),
                        }),
                        span: sp(5, 5),
                    },
                ]),
                span: sp(1, 1),
            },
            FnDef {
                name: "via_elementwise".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Slice(Box::new(Type::I32)),
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "buf".into(),
                        mutable: true,
                        ty: None,
                        value: Expr::UninitBufNew {
                            elem_ty: Type::I32,
                            len: Some(2),
                            span: sp(8, 19),
                        },
                        span: sp(8, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::BufWrite {
                            target: Place::var("buf", sp(9, 15)),
                            index: Box::new(lit_usize(0, 9)),
                            value: Box::new(lit_i32(10, 9)),
                            span: sp(9, 5),
                        },
                        span: sp(9, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::BufWrite {
                            target: Place::var("buf", sp(10, 15)),
                            index: Box::new(lit_usize(1, 10)),
                            value: Box::new(lit_i32(20, 10)),
                            span: sp(10, 5),
                        },
                        span: sp(10, 5),
                    },
                    // All 2 indices written -> transitions to Initialized -> BufFreeze succeeds!
                    Stmt::Return {
                        value: Some(Expr::BufFreeze {
                            target: Place::var("buf", sp(11, 23)),
                            span: sp(11, 12),
                        }),
                        span: sp(11, 5),
                    },
                ]),
                span: sp(7, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors: {}",
        report.render_human(None)
    );
}

#[test]
fn where_contract_proven_runtime_trap_and_violated() {
    let div_pos = FnDef {
        name: "div_pos".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "a".into(),
                mode: ParamMode::Let,
                ty: Type::I32,
                span: sp(1, 12),
            },
            Param {
                name: "b".into(),
                mode: ParamMode::Let,
                ty: Type::I32,
                span: sp(1, 20),
            },
        ],
        ret_ty: Type::I32,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Gt,
                lhs: ContractTerm::Var("b".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(1, 35),
        }],
        body: None,
        span: sp(1, 1),
    };

    // 1. StaticallyProven (constant + if-refinement) & RuntimeTrapRequired (unconstrained param)
    let ok_module = Module {
        name: "contracts_ok".into(),
        structs: vec![],
        functions: vec![
            div_pos.clone(),
            FnDef {
                name: "caller".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "n".into(),
                    mode: ParamMode::Let,
                    ty: Type::I32,
                    span: sp(2, 11),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    // Call 1: constant 5 > 0 -> StaticallyProven
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "div_pos".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: lit_i32(10, 3),
                                    span: sp(3, 13),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: lit_i32(5, 3),
                                    span: sp(3, 17),
                                },
                            ],
                            span: sp(3, 5),
                        },
                        span: sp(3, 5),
                    },
                    // Call 2: inside `if n > 0` -> StaticallyProven
                    Stmt::If {
                        cond: Expr::Binary {
                            op: BinOp::Gt,
                            lhs: Box::new(var("n", 4, 8)),
                            rhs: Box::new(lit_i32(0, 4)),
                            span: sp(4, 8),
                        },
                        then_branch: vec![Stmt::Expr {
                            expr: Expr::Call {
                                callee: "div_pos".into(),
                                args: vec![
                                    Arg {
                                        mode: ArgMode::Let,
                                        expr: lit_i32(10, 5),
                                        span: sp(5, 17),
                                    },
                                    Arg {
                                        mode: ArgMode::Let,
                                        expr: var("n", 5, 21),
                                        span: sp(5, 21),
                                    },
                                ],
                                span: sp(5, 9),
                            },
                            span: sp(5, 9),
                        }],
                        else_branch: vec![],
                        span: sp(4, 5),
                    },
                    // Call 3: unconstrained `n` -> RuntimeTrapRequired
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "div_pos".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: lit_i32(10, 7),
                                    span: sp(7, 13),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("n", 7, 17),
                                    span: sp(7, 17),
                                },
                            ],
                            span: sp(7, 5),
                        },
                        span: sp(7, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let ok_report = check_module(&ok_module);
    assert!(
        ok_report.is_ok(),
        "unexpected errors: {}",
        ok_report.render_human(None)
    );
    assert_eq!(ok_report.contracts.len(), 3);
    assert_eq!(
        ok_report.contracts[0].verdict,
        ContractVerdict::StaticallyProven
    );
    assert_eq!(
        ok_report.contracts[1].verdict,
        ContractVerdict::StaticallyProven
    );
    assert_eq!(
        ok_report.contracts[2].verdict,
        ContractVerdict::RuntimeTrapRequired
    );

    // 2. StaticallyViolated: passing 0 to `where b > 0`
    let bad_module = Module {
        name: "contracts_fail".into(),
        structs: vec![],
        functions: vec![
            div_pos,
            FnDef {
                name: "bad_caller".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::I32,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::Call {
                        callee: "div_pos".into(),
                        args: vec![
                            Arg {
                                mode: ArgMode::Let,
                                expr: lit_i32(10, 3),
                                span: sp(3, 20),
                            },
                            Arg {
                                mode: ArgMode::Let,
                                expr: lit_i32(0, 3),
                                span: sp(3, 24),
                            },
                        ],
                        span: sp(3, 12),
                    }),
                    span: sp(3, 5),
                }]),
                span: sp(2, 1),
            },
        ],
    };

    let bad_report = check_module(&bad_module);
    assert!(!bad_report.is_ok());
    assert!(bad_report.has_error(DiagnosticCode::E3004ContractViolated));
    assert_eq!(
        bad_report.contracts[0].verdict,
        ContractVerdict::StaticallyViolated
    );
}

#[test]
fn where_contract_buf_len_bounds_and_oob_write() {
    let module = Module {
        name: "buf_contracts".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "check_bounds".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "buf".into(),
                    mutable: true,
                    ty: None,
                    value: Expr::UninitBufNew {
                        elem_ty: Type::I32,
                        len: Some(4),
                        span: sp(2, 19),
                    },
                    span: sp(2, 5),
                },
                Stmt::Let {
                    name: "idx".into(),
                    mutable: false,
                    ty: Some(Type::Usize),
                    value: lit_usize(2, 3),
                    span: sp(3, 5),
                },
                // 2 < buf.len (4) -> StaticallyProven
                Stmt::WhereCheck {
                    clause: WhereClause {
                        predicate: Predicate::Cmp {
                            op: CmpOp::Lt,
                            lhs: ContractTerm::Var("idx".into()),
                            rhs: ContractTerm::Len("buf".into()),
                        },
                        span: sp(4, 5),
                    },
                },
                // Out-of-bounds write at index 4 on len 4 -> E3003
                Stmt::Expr {
                    expr: Expr::BufWrite {
                        target: Place::var("buf", sp(5, 15)),
                        index: Box::new(lit_usize(4, 5)),
                        value: Box::new(lit_i32(99, 5)),
                        span: sp(5, 5),
                    },
                    span: sp(5, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.contracts[0].verdict,
        ContractVerdict::StaticallyProven
    );
    assert!(report.has_error(DiagnosticCode::E3003InvalidBufOp));
}

// ============================================================================
// 4. Dual-Track Diagnostics (Human + Machine-Readable JSON)
// ============================================================================

#[test]
fn dual_track_human_and_json_diagnostics() {
    let source = "fn swap(inout a: i32, inout b: i32)\nfn bad() {\n    let mut x: i32 = 1;\n    swap(inout x, inout x);\n}\n";
    let module = Module {
        name: "diag_test".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "swap".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I32,
                        span: sp(1, 9),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I32,
                        span: sp(1, 23),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: Some(Type::I32),
                        value: lit_i32(1, 3),
                        span: sp(3, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "swap".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 4, 16),
                                    span: Span::new("test.fmx", 10, 17, 4, 10),
                                },
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 4, 25),
                                    span: Span::new("test.fmx", 19, 26, 4, 19),
                                },
                            ],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());

    // Human-readable output checks
    let human = report.render_human(Some(source));
    assert!(human.contains("error[E1003]:"));
    assert!(human.contains("--> test.fmx:4:19"));
    assert!(human.contains("swap(inout x, inout x);"));
    assert!(human.contains("^^^^^^^"));
    assert!(human.contains("= reason:"));
    assert!(human.contains("= note:"));
    assert!(human.contains("= help:"));

    // Machine-readable JSON output checks
    let json = report.render_json();
    assert!(json.starts_with('{') && json.ends_with('}'));
    assert!(json.contains("\"ok\":false"));
    assert!(json.contains("\"error_count\":1"));
    assert!(json.contains("\"code\":\"E1003\""));
    assert!(json.contains("\"severity\":\"error\""));
    assert!(json.contains("\"file\":\"test.fmx\""));
    assert!(json.contains("\"line\":4"));
    assert!(json.contains("\"col\":19"));
    assert!(json.contains("\"reason\":"));
    assert!(json.contains("\"suggestion\":"));
    assert!(json.contains("\"related\":[{"));
    assert!(json.contains("\"contracts\":[]"));
}

// ============================================================================
// 5. Loops, Cross-Iteration Move Safety, Array/Slice HIR, Contract Elimination
//    Query API & Inferred Locals Type Table
// ============================================================================

#[test]
fn compile_fail_while_loop_sink_use_after_move() {
    let module = Module {
        name: "while_move".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "consume".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "v".into(),
                    mode: ParamMode::Sink,
                    ty: Type::Str,
                    span: sp(1, 12),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad_while".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "flag".into(),
                    mode: ParamMode::Let,
                    ty: Type::Bool,
                    span: sp(2, 14),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "msg".into(),
                        mutable: false,
                        ty: Some(Type::Str),
                        value: lit_str("owned", 3),
                        span: sp(3, 5),
                    },
                    Stmt::While {
                        cond: var("flag", 4, 11),
                        body: vec![Stmt::Expr {
                            expr: Expr::Call {
                                callee: "consume".into(),
                                args: vec![Arg {
                                    mode: ArgMode::Sink,
                                    expr: var("msg", 5, 22),
                                    span: sp(5, 17),
                                }],
                                span: sp(5, 9),
                            },
                            span: sp(5, 9),
                        }],
                        span: sp(4, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1002UseAfterMove));
}

#[test]
fn compile_fail_for_range_sink_use_after_move_and_var_scope() {
    let module = Module {
        name: "for_move_and_scope".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "consume".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "v".into(),
                    mode: ParamMode::Sink,
                    ty: Type::Str,
                    span: sp(1, 12),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad_for".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Usize,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "token".into(),
                        mutable: false,
                        ty: Some(Type::Str),
                        value: lit_str("tok", 3),
                        span: sp(3, 5),
                    },
                    Stmt::ForRange {
                        var: "i".into(),
                        start: lit_usize(0, 4),
                        end: lit_usize(4, 4),
                        body: vec![Stmt::Expr {
                            expr: Expr::Call {
                                callee: "consume".into(),
                                args: vec![Arg {
                                    mode: ArgMode::Sink,
                                    expr: var("token", 5, 22),
                                    span: sp(5, 17),
                                }],
                                span: sp(5, 9),
                            },
                            span: sp(5, 9),
                        }],
                        span: sp(4, 5),
                    },
                    // Loop variable `i` must not be visible outside the `for` scope.
                    Stmt::Return {
                        value: Some(var("i", 7, 12)),
                        span: sp(7, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1002UseAfterMove));
    assert!(report.has_error(DiagnosticCode::E1005UndefinedSymbol));
}

#[test]
fn pass_loops_reinit_local_sink_and_array_slice_ops() {
    let proven_in_for = sp(12, 9);
    let module = Module {
        name: "loops_ok".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "consume".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "v".into(),
                    mode: ParamMode::Sink,
                    ty: Type::Str,
                    span: sp(1, 12),
                }],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "good_loops".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "flag".into(),
                    mode: ParamMode::Let,
                    ty: Type::Bool,
                    span: sp(2, 15),
                }],
                ret_ty: Type::I32,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    // Re-initializing an outer variable after `sink` in a `while` loop is valid.
                    Stmt::Let {
                        name: "s".into(),
                        mutable: true,
                        ty: Some(Type::Str),
                        value: lit_str("init", 3),
                        span: sp(3, 5),
                    },
                    Stmt::While {
                        cond: var("flag", 4, 11),
                        body: vec![
                            Stmt::Expr {
                                expr: Expr::Call {
                                    callee: "consume".into(),
                                    args: vec![Arg {
                                        mode: ArgMode::Sink,
                                        expr: var("s", 5, 22),
                                        span: sp(5, 17),
                                    }],
                                    span: sp(5, 9),
                                },
                                span: sp(5, 9),
                            },
                            Stmt::Assign {
                                place: Place::var("s", sp(6, 9)),
                                value: lit_str("refill", 6),
                                span: sp(6, 9),
                            },
                        ],
                        span: sp(4, 5),
                    },
                    // Array literal + SliceLen + ForRange with statically proven bounds check.
                    Stmt::Let {
                        name: "arr".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::ArrayLit {
                            elems: vec![lit_i32(10, 9), lit_i32(20, 9), lit_i32(30, 9)],
                            span: sp(9, 15),
                        },
                        span: sp(9, 5),
                    },
                    Stmt::Let {
                        name: "sum".into(),
                        mutable: true,
                        ty: None,
                        value: lit_i32(0, 10),
                        span: sp(10, 5),
                    },
                    Stmt::ForRange {
                        var: "i".into(),
                        start: lit_usize(0, 11),
                        end: Expr::SliceLen {
                            target: Box::new(var("arr", 11, 20)),
                            span: sp(11, 20),
                        },
                        body: vec![
                            Stmt::WhereCheck {
                                clause: WhereClause {
                                    predicate: Predicate::Cmp {
                                        op: CmpOp::Lt,
                                        lhs: ContractTerm::Var("i".into()),
                                        rhs: ContractTerm::Len("arr".into()),
                                    },
                                    span: proven_in_for.clone(),
                                },
                            },
                            Stmt::Let {
                                name: "elem".into(),
                                mutable: false,
                                ty: None,
                                value: Expr::Index {
                                    target: Box::new(var("arr", 13, 20)),
                                    index: Box::new(var("i", 13, 24)),
                                    span: sp(13, 20),
                                },
                                span: sp(13, 9),
                            },
                            // Moving a loop-local variable inside the loop is valid.
                            Stmt::Let {
                                name: "tmp".into(),
                                mutable: false,
                                ty: None,
                                value: lit_str("ephemeral", 14),
                                span: sp(14, 9),
                            },
                            Stmt::Expr {
                                expr: Expr::Call {
                                    callee: "consume".into(),
                                    args: vec![Arg {
                                        mode: ArgMode::Sink,
                                        expr: var("tmp", 15, 22),
                                        span: sp(15, 17),
                                    }],
                                    span: sp(15, 9),
                                },
                                span: sp(15, 9),
                            },
                            Stmt::Assign {
                                place: Place::var("sum", sp(16, 9)),
                                value: Expr::Binary {
                                    op: BinOp::Add,
                                    lhs: Box::new(var("sum", 16, 15)),
                                    rhs: Box::new(var("elem", 16, 21)),
                                    span: sp(16, 15),
                                },
                                span: sp(16, 9),
                            },
                        ],
                        span: sp(11, 5),
                    },
                    Stmt::Return {
                        value: Some(var("sum", 18, 12)),
                        span: sp(18, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors: {:?}",
        report.diagnostics
    );
    assert!(report.is_contract_statically_proven(&proven_in_for));
}

#[test]
fn contract_elimination_query_api_proven_vs_runtime_trap() {
    let proven_const_span = sp(4, 5);
    let proven_loop_span = sp(6, 9);
    let runtime_trap_span = sp(8, 5);
    let unrelated_span = sp(99, 1);

    let module = Module {
        name: "contract_elim_api".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "verify_contracts".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "unknown_y".into(),
                mode: ParamMode::Let,
                ty: Type::I32,
                span: sp(1, 21),
            }],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "x".into(),
                    mutable: false,
                    ty: Some(Type::I32),
                    value: lit_i32(7, 3),
                    span: sp(3, 5),
                },
                Stmt::WhereCheck {
                    clause: WhereClause {
                        predicate: Predicate::Cmp {
                            op: CmpOp::Gt,
                            lhs: ContractTerm::Var("x".into()),
                            rhs: ContractTerm::Int(0),
                        },
                        span: proven_const_span.clone(),
                    },
                },
                Stmt::ForRange {
                    var: "i".into(),
                    start: lit_usize(0, 5),
                    end: lit_usize(8, 5),
                    body: vec![Stmt::WhereCheck {
                        clause: WhereClause {
                            predicate: Predicate::Cmp {
                                op: CmpOp::Lt,
                                lhs: ContractTerm::Var("i".into()),
                                rhs: ContractTerm::Int(8),
                            },
                            span: proven_loop_span.clone(),
                        },
                    }],
                    span: sp(5, 5),
                },
                Stmt::WhereCheck {
                    clause: WhereClause {
                        predicate: Predicate::Cmp {
                            op: CmpOp::Gt,
                            lhs: ContractTerm::Var("unknown_y".into()),
                            rhs: ContractTerm::Int(0),
                        },
                        span: runtime_trap_span.clone(),
                    },
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors: {:?}",
        report.diagnostics
    );
    assert!(report.is_contract_statically_proven(&proven_const_span));
    assert!(report.is_contract_statically_proven(&proven_loop_span));
    assert!(!report.is_contract_statically_proven(&runtime_trap_span));
    assert!(!report.is_contract_statically_proven(&unrelated_span));

    let proven_spans = report.proven_contract_spans();
    assert_eq!(proven_spans.len(), 2);
    assert!(proven_spans.contains(&proven_const_span));
    assert!(proven_spans.contains(&proven_loop_span));
    assert!(!proven_spans.contains(&runtime_trap_span));
}

#[test]
fn inferred_locals_type_table_output() {
    let module = Module {
        name: "inferred_types".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "may_fail".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Fallible {
                    ok: Box::new(Type::I64),
                    err: Box::new(Type::Str),
                },
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "compute".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "seed".into(),
                    mode: ParamMode::Let,
                    ty: Type::I32,
                    span: sp(2, 12),
                }],
                ret_ty: Type::I64,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "inferred_sum".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Binary {
                            op: BinOp::Add,
                            lhs: Box::new(var("seed", 3, 24)),
                            rhs: Box::new(lit_i32(1, 3)),
                            span: sp(3, 24),
                        },
                        span: sp(3, 5),
                    },
                    Stmt::Let {
                        name: "nums".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::ArrayLit {
                            elems: vec![lit_i32(1, 4), lit_i32(2, 4)],
                            span: sp(4, 16),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Let {
                        name: "n".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::SliceLen {
                            target: Box::new(var("nums", 5, 13)),
                            span: sp(5, 13),
                        },
                        span: sp(5, 5),
                    },
                    Stmt::ForRange {
                        var: "idx".into(),
                        start: lit_usize(0, 6),
                        end: var("n", 6, 20),
                        body: vec![Stmt::Let {
                            name: "item".into(),
                            mutable: false,
                            ty: None,
                            value: Expr::Index {
                                target: Box::new(var("nums", 7, 20)),
                                index: Box::new(var("idx", 7, 25)),
                                span: sp(7, 20),
                            },
                            span: sp(7, 9),
                        }],
                        span: sp(6, 5),
                    },
                    Stmt::Let {
                        name: "recovered".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Catch {
                            expr: Box::new(Expr::Call {
                                callee: "may_fail".into(),
                                args: vec![],
                                span: sp(9, 25),
                            }),
                            err_binding: "err_msg".into(),
                            fallback: Box::new(Expr::Lit {
                                lit: Literal::I64(0),
                                span: sp(9, 45),
                            }),
                            span: sp(9, 19),
                        },
                        span: sp(9, 5),
                    },
                    Stmt::Return {
                        value: Some(var("recovered", 10, 12)),
                        span: sp(10, 5),
                    },
                ]),
                span: sp(2, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors: {:?}",
        report.diagnostics
    );

    assert_eq!(
        report
            .inferred_locals
            .get(&("compute".into(), "seed".into())),
        Some(&Type::I32)
    );
    assert_eq!(
        report.inferred_local_type("compute", "inferred_sum"),
        Some(&Type::I32)
    );
    assert_eq!(
        report.inferred_local_type("compute", "nums"),
        Some(&Type::Slice(Box::new(Type::I32)))
    );
    assert_eq!(
        report.inferred_local_type("compute", "n"),
        Some(&Type::Usize)
    );
    assert_eq!(
        report.inferred_local_type("compute", "idx"),
        Some(&Type::Usize)
    );
    assert_eq!(
        report.inferred_local_type("compute", "item"),
        Some(&Type::I32)
    );
    assert_eq!(
        report.inferred_local_type("compute", "err_msg"),
        Some(&Type::Str)
    );
    assert_eq!(
        report.inferred_local_type("compute", "recovered"),
        Some(&Type::I64)
    );

    let json = report.render_json();
    assert!(json.contains("\"inferred_locals\":{"));
    assert!(json.contains("\"compute::inferred_sum\":\"i32\""));
    assert!(json.contains("\"compute::idx\":\"usize\""));
    assert!(json.contains("\"compute::nums\":\"[i32]\""));
}

// ============================================================================
// 6. Floating-Point Arithmetic & Fixed-Length Array / SoA Field Indexing
// ============================================================================

#[test]
fn pass_float_f32_and_f64_ops_and_reject_mixed_float_mismatch() {
    assert!(Type::F32.is_copy());
    assert!(Type::F32.is_float());
    assert!(Type::F64.is_copy());
    assert!(Type::F64.is_float());
    assert!(!Type::I32.is_float());
    assert_eq!(Type::F32.to_string(), "f32");
    assert_eq!(Type::F64.to_string(), "f64");
    assert_eq!(Literal::f32(1.5), Literal::F32(1.5_f32.to_bits()));
    assert_eq!(Literal::f64(-2.25), Literal::F64((-2.25_f64).to_bits()));

    let lit_f32 = |v: f32, line: usize| Expr::Lit {
        lit: Literal::f32(v),
        span: sp(line, 5),
    };
    let lit_f64 = |v: f64, line: usize| Expr::Lit {
        lit: Literal::f64(v),
        span: sp(line, 5),
    };

    let ok_module = Module {
        name: "float_ops".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "eval_f32".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Let,
                        ty: Type::F32,
                        span: sp(1, 10),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Let,
                        ty: Type::F32,
                        span: sp(1, 20),
                    },
                ],
                ret_ty: Type::Bool,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "sum".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Binary {
                            op: BinOp::Add,
                            lhs: Box::new(var("a", 2, 10)),
                            rhs: Box::new(var("b", 2, 14)),
                            span: sp(2, 10),
                        },
                        span: sp(2, 5),
                    },
                    Stmt::Let {
                        name: "diff".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Binary {
                            op: BinOp::Sub,
                            lhs: Box::new(var("sum", 3, 10)),
                            rhs: Box::new(lit_f32(0.5, 3)),
                            span: sp(3, 10),
                        },
                        span: sp(3, 5),
                    },
                    Stmt::Let {
                        name: "scaled".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Binary {
                            op: BinOp::Div,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::Mul,
                                lhs: Box::new(var("diff", 4, 10)),
                                rhs: Box::new(lit_f32(2.0, 4)),
                                span: sp(4, 10),
                            }),
                            rhs: Box::new(Expr::Unary {
                                op: UnOp::Neg,
                                operand: Box::new(var("b", 4, 24)),
                                span: sp(4, 23),
                            }),
                            span: sp(4, 10),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Let {
                        name: "c1".into(),
                        mutable: false,
                        ty: Some(Type::Bool),
                        value: Expr::Binary {
                            op: BinOp::Lt,
                            lhs: Box::new(var("scaled", 5, 10)),
                            rhs: Box::new(var("a", 5, 19)),
                            span: sp(5, 10),
                        },
                        span: sp(5, 5),
                    },
                    Stmt::Let {
                        name: "c2".into(),
                        mutable: false,
                        ty: Some(Type::Bool),
                        value: Expr::Binary {
                            op: BinOp::Ge,
                            lhs: Box::new(var("sum", 6, 10)),
                            rhs: Box::new(var("diff", 6, 17)),
                            span: sp(6, 10),
                        },
                        span: sp(6, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Binary {
                            op: BinOp::And,
                            lhs: Box::new(var("c1", 7, 12)),
                            rhs: Box::new(var("c2", 7, 18)),
                            span: sp(7, 12),
                        }),
                        span: sp(7, 5),
                    },
                ]),
                span: sp(1, 1),
            },
            FnDef {
                name: "eval_f64".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "x".into(),
                    mode: ParamMode::Let,
                    ty: Type::F64,
                    span: sp(10, 10),
                }],
                ret_ty: Type::Bool,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "neg_x".into(),
                        mutable: false,
                        ty: None,
                        value: Expr::Unary {
                            op: UnOp::Neg,
                            operand: Box::new(var("x", 11, 15)),
                            span: sp(11, 14),
                        },
                        span: sp(11, 5),
                    },
                    Stmt::Let {
                        name: "y".into(),
                        mutable: false,
                        ty: Some(Type::F64),
                        value: Expr::Binary {
                            op: BinOp::Mul,
                            lhs: Box::new(var("neg_x", 12, 10)),
                            rhs: Box::new(lit_f64(3.5, 12)),
                            span: sp(12, 10),
                        },
                        span: sp(12, 5),
                    },
                    Stmt::Let {
                        name: "le_ok".into(),
                        mutable: false,
                        ty: Some(Type::Bool),
                        value: Expr::Binary {
                            op: BinOp::Le,
                            lhs: Box::new(var("y", 13, 10)),
                            rhs: Box::new(var("x", 13, 15)),
                            span: sp(13, 10),
                        },
                        span: sp(13, 5),
                    },
                    Stmt::Let {
                        name: "gt_ok".into(),
                        mutable: false,
                        ty: Some(Type::Bool),
                        value: Expr::Binary {
                            op: BinOp::Gt,
                            lhs: Box::new(var("x", 14, 10)),
                            rhs: Box::new(lit_f64(0.0, 14)),
                            span: sp(14, 10),
                        },
                        span: sp(14, 5),
                    },
                    Stmt::Let {
                        name: "eq_ne".into(),
                        mutable: false,
                        ty: Some(Type::Bool),
                        value: Expr::Binary {
                            op: BinOp::Or,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::Eq,
                                lhs: Box::new(var("y", 15, 10)),
                                rhs: Box::new(var("x", 15, 15)),
                                span: sp(15, 10),
                            }),
                            rhs: Box::new(Expr::Binary {
                                op: BinOp::Ne,
                                lhs: Box::new(var("neg_x", 15, 22)),
                                rhs: Box::new(lit_f64(1.0, 15)),
                                span: sp(15, 22),
                            }),
                            span: sp(15, 10),
                        },
                        span: sp(15, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Binary {
                            op: BinOp::And,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::And,
                                lhs: Box::new(var("le_ok", 16, 12)),
                                rhs: Box::new(var("gt_ok", 16, 21)),
                                span: sp(16, 12),
                            }),
                            rhs: Box::new(var("eq_ne", 16, 30)),
                            span: sp(16, 12),
                        }),
                        span: sp(16, 5),
                    },
                ]),
                span: sp(10, 1),
            },
        ],
    };

    let report = check_module(&ok_module);
    assert!(
        report.is_ok(),
        "expected float ops to pass, got: {}",
        report.render_human(None)
    );
    assert_eq!(
        report.inferred_local_type("eval_f32", "scaled"),
        Some(&Type::F32)
    );
    assert_eq!(
        report.inferred_local_type("eval_f64", "neg_x"),
        Some(&Type::F64)
    );

    // Mixing f32 and f64 in arithmetic must be rejected.
    let bad_module = Module {
        name: "mixed_float".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "bad".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::F32,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![Stmt::Return {
                value: Some(Expr::Binary {
                    op: BinOp::Add,
                    lhs: Box::new(lit_f32(1.0, 2)),
                    rhs: Box::new(lit_f64(2.0, 2)),
                    span: sp(2, 12),
                }),
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let bad_report = check_module(&bad_module);
    assert!(!bad_report.is_ok());
    assert!(bad_report.has_error(DiagnosticCode::E1006TypeMismatch));
}

#[test]
fn pass_fixed_array_and_soa_struct_field_index_read_write() {
    let arr_f32_4 = Type::Array {
        elem: Box::new(Type::F32),
        len: 4,
    };
    assert_eq!(arr_f32_4.to_string(), "[f32; 4]");
    assert!(!arr_f32_4.contains_bare_ref());
    assert!(
        Type::Array {
            elem: Box::new(Type::BorrowedRef {
                mutable: false,
                inner: Box::new(Type::I32),
            }),
            len: 4,
        }
        .contains_bare_ref()
    );

    let module = Module {
        name: "soa_particles".into(),
        structs: vec![StructDef {
            name: "Particles".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "x".into(),
                    ty: arr_f32_4.clone(),
                    span: sp(2, 5),
                },
                FieldDef {
                    name: "vx".into(),
                    ty: arr_f32_4.clone(),
                    span: sp(3, 5),
                },
            ],
            span: sp(1, 1),
        }],
        functions: vec![FnDef {
            name: "step".into(),
            abi: FnAbi::Fermix,
            params: vec![
                Param {
                    name: "p".into(),
                    mode: ParamMode::Inout,
                    ty: Type::Struct("Particles".into()),
                    span: sp(6, 10),
                },
                Param {
                    name: "dt".into(),
                    mode: ParamMode::Let,
                    ty: Type::F32,
                    span: sp(6, 30),
                },
            ],
            ret_ty: Type::F32,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                // Mutable local fixed-length array initialized from array literal of matching length
                Stmt::Let {
                    name: "scratch".into(),
                    mutable: true,
                    ty: Some(Type::Array {
                        elem: Box::new(Type::F32),
                        len: 2,
                    }),
                    value: Expr::ArrayLit {
                        elems: vec![
                            Expr::Lit {
                                lit: Literal::f32(0.0),
                                span: sp(7, 25),
                            },
                            Expr::Lit {
                                lit: Literal::f32(1.0),
                                span: sp(7, 30),
                            },
                        ],
                        span: sp(7, 24),
                    },
                    span: sp(7, 5),
                },
                Stmt::IndexAssign {
                    target: var("scratch", 8, 5),
                    index: lit_usize(1, 8),
                    value: Expr::Lit {
                        lit: Literal::f32(2.5),
                        span: sp(8, 18),
                    },
                    span: sp(8, 5),
                },
                // SoA loop: for i in 0..4 { p.x[i] = p.x[i] + p.vx[i] * dt; }
                Stmt::ForRange {
                    var: "i".into(),
                    start: lit_usize(0, 9),
                    end: lit_usize(4, 9),
                    body: vec![Stmt::IndexAssign {
                        target: Expr::Place(Place::field("p", "x", sp(10, 9))),
                        index: var("i", 10, 13),
                        value: Expr::Binary {
                            op: BinOp::Add,
                            lhs: Box::new(Expr::Index {
                                target: Box::new(Expr::Place(Place::field("p", "x", sp(10, 18)))),
                                index: Box::new(var("i", 10, 22)),
                                span: sp(10, 18),
                            }),
                            rhs: Box::new(Expr::Binary {
                                op: BinOp::Mul,
                                lhs: Box::new(Expr::Index {
                                    target: Box::new(Expr::Place(Place::field(
                                        "p",
                                        "vx",
                                        sp(10, 27),
                                    ))),
                                    index: Box::new(var("i", 10, 32)),
                                    span: sp(10, 27),
                                }),
                                rhs: Box::new(var("dt", 10, 37)),
                                span: sp(10, 27),
                            }),
                            span: sp(10, 18),
                        },
                        span: sp(10, 9),
                    }],
                    span: sp(9, 5),
                },
                Stmt::Return {
                    value: Some(Expr::Binary {
                        op: BinOp::Add,
                        lhs: Box::new(Expr::Index {
                            target: Box::new(Expr::Place(Place::field("p", "x", sp(12, 12)))),
                            index: Box::new(lit_usize(3, 12)),
                            span: sp(12, 12),
                        }),
                        rhs: Box::new(Expr::Index {
                            target: Box::new(var("scratch", 12, 22)),
                            index: Box::new(lit_usize(1, 12)),
                            span: sp(12, 22),
                        }),
                        span: sp(12, 12),
                    }),
                    span: sp(12, 5),
                },
            ]),
            span: sp(6, 1),
        }],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "expected SoA fixed-array read/write to pass, got: {}",
        report.render_human(None)
    );
    assert_eq!(
        report.inferred_local_type("step", "scratch"),
        Some(&Type::Array {
            elem: Box::new(Type::F32),
            len: 2,
        })
    );
}

#[test]
fn compile_fail_array_static_oob_and_immutable_element_assign() {
    let arr_f32_4 = Type::Array {
        elem: Box::new(Type::F32),
        len: 4,
    };

    let module = Module {
        name: "array_safety_fail".into(),
        structs: vec![StructDef {
            name: "Particles".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "x".into(),
                ty: arr_f32_4.clone(),
                span: sp(2, 5),
            }],
            span: sp(1, 1),
        }],
        functions: vec![
            // 1. Static OOB read (`p.x[4]`) and OOB write (`p.x[5] = 1.0`)
            FnDef {
                name: "oob_access".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "p".into(),
                    mode: ParamMode::Inout,
                    ty: Type::Struct("Particles".into()),
                    span: sp(5, 10),
                }],
                ret_ty: Type::F32,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::IndexAssign {
                        target: Expr::Place(Place::field("p", "x", sp(6, 5))),
                        index: lit_usize(5, 6),
                        value: Expr::Lit {
                            lit: Literal::f32(1.0),
                            span: sp(6, 15),
                        },
                        span: sp(6, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Index {
                            target: Box::new(Expr::Place(Place::field("p", "x", sp(7, 12)))),
                            index: Box::new(lit_usize(4, 7)),
                            span: sp(7, 12),
                        }),
                        span: sp(7, 5),
                    },
                ]),
                span: sp(5, 1),
            },
            // 2. Immutable element assignment on `let` parameter (`p.x[0] = 0.0`) and `let` local array
            FnDef {
                name: "immut_assign".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "p".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("Particles".into()),
                        span: sp(10, 10),
                    },
                    Param {
                        name: "arr".into(),
                        mode: ParamMode::Let,
                        ty: arr_f32_4,
                        span: sp(10, 25),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::IndexAssign {
                        target: Expr::Place(Place::field("p", "x", sp(11, 5))),
                        index: lit_usize(0, 11),
                        value: Expr::Lit {
                            lit: Literal::f32(0.0),
                            span: sp(11, 15),
                        },
                        span: sp(11, 5),
                    },
                    Stmt::IndexAssign {
                        target: var("arr", 12, 5),
                        index: lit_usize(1, 12),
                        value: Expr::Lit {
                            lit: Literal::f32(2.0),
                            span: sp(12, 15),
                        },
                        span: sp(12, 5),
                    },
                ]),
                span: sp(10, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());

    let oob_errors = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E3003InvalidBufOp)
        .count();
    let immut_errors = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E1008ImmutableMutation)
        .count();

    assert_eq!(
        oob_errors,
        2,
        "expected 2 OOB errors, got: {}",
        report.render_human(None)
    );
    assert_eq!(
        immut_errors,
        2,
        "expected 2 immutable mutation errors, got: {}",
        report.render_human(None)
    );
}

// ============================================================================
// 5. FFI Safety (`extern "C"`, `export "C"`, `using (FFI)`, `resilient` ABI)
// ============================================================================

#[test]
fn compile_fail_extern_c_call_without_ffi_capability() {
    let module = Module {
        name: "ffi_cap_fail".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "hypot".into(),
                abi: FnAbi::ExternC,
                params: vec![
                    Param {
                        name: "x".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(1, 20),
                    },
                    Param {
                        name: "y".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(1, 28),
                    },
                ],
                ret_ty: Type::F64,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            // Non-main helper without `using (FFI)` must fail with E2004.
            FnDef {
                name: "pure_norm".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(3, 14),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(3, 22),
                    },
                ],
                ret_ty: Type::F64,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::Call {
                        callee: "hypot".into(),
                        args: vec![
                            Arg {
                                mode: ArgMode::Let,
                                expr: var("a", 4, 18),
                                span: sp(4, 18),
                            },
                            Arg {
                                mode: ArgMode::Let,
                                expr: var("b", 4, 21),
                                span: sp(4, 21),
                            },
                        ],
                        span: sp(4, 12),
                    }),
                    span: sp(4, 5),
                }]),
                span: sp(3, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(report.error_count(), 1);
    assert!(report.has_error(DiagnosticCode::E2004MissingFfiCapability));
}

#[test]
fn pass_extern_c_call_with_ffi_capability_and_from_main() {
    let module = Module {
        name: "ffi_cap_ok".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "hypot".into(),
                abi: FnAbi::ExternC,
                params: vec![
                    Param {
                        name: "x".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(1, 20),
                    },
                    Param {
                        name: "y".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(1, 28),
                    },
                ],
                ret_ty: Type::F64,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "norm".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(3, 10),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Let,
                        ty: Type::F64,
                        span: sp(3, 18),
                    },
                ],
                ret_ty: Type::F64,
                using: vec![Capability::Ffi],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::Call {
                        callee: "hypot".into(),
                        args: vec![
                            Arg {
                                mode: ArgMode::Let,
                                expr: var("a", 4, 18),
                                span: sp(4, 18),
                            },
                            Arg {
                                mode: ArgMode::Let,
                                expr: var("b", 4, 21),
                                span: sp(4, 21),
                            },
                        ],
                        span: sp(4, 12),
                    }),
                    span: sp(4, 5),
                }]),
                span: sp(3, 1),
            },
            // `main` is allowed to call `extern "C"` and `using (FFI)` functions directly.
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::F64,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "v".into(),
                        mutable: false,
                        ty: Some(Type::F64),
                        value: Expr::Call {
                            callee: "norm".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: Expr::Lit {
                                        lit: Literal::f64(3.0),
                                        span: sp(7, 18),
                                    },
                                    span: sp(7, 18),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: Expr::Lit {
                                        lit: Literal::f64(4.0),
                                        span: sp(7, 23),
                                    },
                                    span: sp(7, 23),
                                },
                            ],
                            span: sp(7, 13),
                        },
                        span: sp(7, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Call {
                            callee: "hypot".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("v", 8, 18),
                                    span: sp(8, 18),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: Expr::Lit {
                                        lit: Literal::f64(12.0),
                                        span: sp(8, 21),
                                    },
                                    span: sp(8, 21),
                                },
                            ],
                            span: sp(8, 12),
                        }),
                        span: sp(8, 5),
                    },
                ]),
                span: sp(6, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "unexpected errors:\n{}",
        report.render_human(None)
    );
}

#[test]
fn compile_fail_resilient_struct_by_value_across_c_abi() {
    let module = Module {
        name: "ffi_resilient_fail".into(),
        structs: vec![
            StructDef {
                name: "Account".into(),
                is_resilient: true,
                fields: vec![FieldDef {
                    name: "balance".into(),
                    ty: Type::I64,
                    span: sp(2, 5),
                }],
                span: sp(1, 1),
            },
            StructDef {
                name: "Vec2".into(),
                is_resilient: false,
                fields: vec![
                    FieldDef {
                        name: "x".into(),
                        ty: Type::F64,
                        span: sp(6, 5),
                    },
                    FieldDef {
                        name: "y".into(),
                        ty: Type::F64,
                        span: sp(7, 5),
                    },
                ],
                span: sp(5, 1),
            },
        ],
        functions: vec![
            // Passing resilient struct by value to extern "C" -> E4001.
            FnDef {
                name: "c_take_account".into(),
                abi: FnAbi::ExternC,
                params: vec![Param {
                    name: "acc".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("Account".into()),
                    span: sp(10, 28),
                }],
                ret_ty: Type::I64,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(10, 1),
            },
            // Returning resilient struct by value from export "C" -> E4001.
            FnDef {
                name: "fermix_make_account".into(),
                abi: FnAbi::ExportC,
                params: vec![],
                ret_ty: Type::Struct("Account".into()),
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::StructInit {
                        struct_name: "Account".into(),
                        fields: vec![(
                            "balance".into(),
                            Expr::Lit {
                                lit: Literal::I64(100),
                                span: sp(13, 30),
                            },
                        )],
                        span: sp(13, 12),
                    }),
                    span: sp(13, 5),
                }]),
                span: sp(12, 1),
            },
            // Passing frozen struct by value across extern "C" -> OK!
            FnDef {
                name: "c_vec2_norm".into(),
                abi: FnAbi::ExternC,
                params: vec![Param {
                    name: "v".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("Vec2".into()),
                    span: sp(16, 25),
                }],
                ret_ty: Type::F64,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(16, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    let abi_errors = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E4001ResilientAcrossCAbi)
        .count();
    assert_eq!(
        abi_errors,
        2,
        "expected 2 E4001 errors, got:\n{}",
        report.render_human(None)
    );
}

#[test]
fn compile_fail_extern_c_inout_aliasing() {
    let module = Module {
        name: "ffi_inout_alias".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "c_swap".into(),
                abi: FnAbi::ExternC,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I64,
                        span: sp(1, 20),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Inout,
                        ty: Type::I64,
                        span: sp(1, 35),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "bad_ffi_swap".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Ffi],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: Some(Type::I64),
                        value: Expr::Lit {
                            lit: Literal::I64(42),
                            span: sp(4, 15),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "c_swap".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 5, 18),
                                    span: sp(5, 12),
                                },
                                Arg {
                                    mode: ArgMode::Inout,
                                    expr: var("x", 5, 27),
                                    span: sp(5, 21),
                                },
                            ],
                            span: sp(5, 5),
                        },
                        span: sp(5, 5),
                    },
                ]),
                span: sp(3, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert!(report.has_error(DiagnosticCode::E1003AliasingViolation));
    assert!(!report.has_error(DiagnosticCode::E2004MissingFfiCapability));
}

// ============================================================================
// 7. Tagged Enums, Exhaustive `match` (E3005), and Interface Checking (E3006)
// ============================================================================

#[test]
fn compile_fail_non_exhaustive_enum_match() {
    use fermix_check::{
        EnumDef, EnumVariantDef, ExtendedModule, MatchArm, MatchPattern, check_extended_module,
    };

    let shape_enum = EnumDef {
        name: "Shape".into(),
        variants: vec![
            EnumVariantDef {
                name: "Point".into(),
                payload: vec![],
                span: sp(2, 5),
            },
            EnumVariantDef {
                name: "Circle".into(),
                payload: vec![Type::I64],
                span: sp(3, 5),
            },
            EnumVariantDef {
                name: "Rect".into(),
                payload: vec![Type::I64, Type::I64],
                span: sp(4, 5),
            },
        ],
        span: sp(1, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "enum_non_exhaustive".into(),
            structs: vec![],
            functions: vec![FnDef {
                name: "measure".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "s".into(),
                    mode: ParamMode::Let,
                    ty: Type::Enum("Shape".into()),
                    span: sp(7, 12),
                }],
                ret_ty: Type::I64,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![Stmt::Return {
                    value: Some(Expr::Match {
                        scrutinee: Box::new(var("s", 8, 18)),
                        arms: vec![
                            MatchArm {
                                pattern: MatchPattern::Variant {
                                    enum_name: Some("Shape".into()),
                                    variant: "Point".into(),
                                    bindings: vec![],
                                },
                                body: Expr::Lit {
                                    lit: Literal::I64(0),
                                    span: sp(9, 25),
                                },
                                span: sp(9, 9),
                            },
                            MatchArm {
                                pattern: MatchPattern::Variant {
                                    enum_name: Some("Shape".into()),
                                    variant: "Circle".into(),
                                    bindings: vec!["r".into()],
                                },
                                body: var("r", 10, 28),
                                span: sp(10, 9),
                            },
                        ],
                        span: sp(8, 12),
                    }),
                    span: sp(8, 5),
                }]),
                span: sp(7, 1),
            }],
        },
        enums: vec![shape_enum],
        interfaces: vec![],
        impls: vec![],
    };

    let report = check_extended_module(&ext);
    assert!(
        report.has_error(DiagnosticCode::E3005NonExhaustiveMatch),
        "expected E3005NonExhaustiveMatch, got: {:?}",
        report.diagnostics
    );
    assert_eq!(DiagnosticCode::E3005NonExhaustiveMatch.as_str(), "E3005");
    assert!(
        report.diagnostics[0].message.contains("Rect"),
        "expected missing variant `Rect` in message, got: {}",
        report.diagnostics[0].message
    );
}

#[test]
fn compile_pass_exhaustive_enum_match_with_payloads_and_wildcard() {
    use fermix_check::{
        EnumDef, EnumVariantDef, ExtendedModule, MatchArm, MatchPattern, check_extended_module,
    };

    let shape_enum = EnumDef {
        name: "Shape".into(),
        variants: vec![
            EnumVariantDef {
                name: "Point".into(),
                payload: vec![],
                span: sp(2, 5),
            },
            EnumVariantDef {
                name: "Circle".into(),
                payload: vec![Type::I64],
                span: sp(3, 5),
            },
            EnumVariantDef {
                name: "Rect".into(),
                payload: vec![Type::I64, Type::I64],
                span: sp(4, 5),
            },
        ],
        span: sp(1, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "enum_exhaustive".into(),
            structs: vec![],
            functions: vec![
                FnDef {
                    name: "area_full".into(),
                    abi: FnAbi::Fermix,
                    params: vec![Param {
                        name: "s".into(),
                        mode: ParamMode::Let,
                        ty: Type::Enum("Shape".into()),
                        span: sp(7, 14),
                    }],
                    ret_ty: Type::I64,
                    using: vec![],
                    where_clauses: vec![],
                    body: Some(vec![Stmt::Return {
                        value: Some(Expr::Match {
                            scrutinee: Box::new(var("s", 8, 18)),
                            arms: vec![
                                MatchArm {
                                    pattern: MatchPattern::Variant {
                                        enum_name: Some("Shape".into()),
                                        variant: "Point".into(),
                                        bindings: vec![],
                                    },
                                    body: Expr::Lit {
                                        lit: Literal::I64(0),
                                        span: sp(9, 25),
                                    },
                                    span: sp(9, 9),
                                },
                                MatchArm {
                                    pattern: MatchPattern::Variant {
                                        enum_name: Some("Shape".into()),
                                        variant: "Circle".into(),
                                        bindings: vec!["r".into()],
                                    },
                                    body: Expr::Binary {
                                        op: BinOp::Mul,
                                        lhs: Box::new(var("r", 10, 28)),
                                        rhs: Box::new(var("r", 10, 32)),
                                        span: sp(10, 28),
                                    },
                                    span: sp(10, 9),
                                },
                                MatchArm {
                                    pattern: MatchPattern::Variant {
                                        enum_name: Some("Shape".into()),
                                        variant: "Rect".into(),
                                        bindings: vec!["w".into(), "h".into()],
                                    },
                                    body: Expr::Binary {
                                        op: BinOp::Mul,
                                        lhs: Box::new(var("w", 11, 28)),
                                        rhs: Box::new(var("h", 11, 32)),
                                        span: sp(11, 28),
                                    },
                                    span: sp(11, 9),
                                },
                            ],
                            span: sp(8, 12),
                        }),
                        span: sp(8, 5),
                    }]),
                    span: sp(7, 1),
                },
                FnDef {
                    name: "is_point_wildcard".into(),
                    abi: FnAbi::Fermix,
                    params: vec![Param {
                        name: "s".into(),
                        mode: ParamMode::Let,
                        ty: Type::Enum("Shape".into()),
                        span: sp(15, 22),
                    }],
                    ret_ty: Type::Bool,
                    using: vec![],
                    where_clauses: vec![],
                    body: Some(vec![Stmt::Return {
                        value: Some(Expr::Match {
                            scrutinee: Box::new(var("s", 16, 18)),
                            arms: vec![
                                MatchArm {
                                    pattern: MatchPattern::Variant {
                                        enum_name: None,
                                        variant: "Point".into(),
                                        bindings: vec![],
                                    },
                                    body: Expr::Lit {
                                        lit: Literal::Bool(true),
                                        span: sp(17, 25),
                                    },
                                    span: sp(17, 9),
                                },
                                MatchArm {
                                    pattern: MatchPattern::Wildcard,
                                    body: Expr::Lit {
                                        lit: Literal::Bool(false),
                                        span: sp(18, 25),
                                    },
                                    span: sp(18, 9),
                                },
                            ],
                            span: sp(16, 12),
                        }),
                        span: sp(16, 5),
                    }]),
                    span: sp(15, 1),
                },
            ],
        },
        enums: vec![shape_enum],
        interfaces: vec![],
        impls: vec![],
    };

    let report = check_extended_module(&ext);
    assert!(
        report.is_ok(),
        "expected exhaustive enum matches to pass, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn compile_fail_missing_and_mismatched_interface_methods() {
    use fermix_check::{
        ExtendedModule, ImplDef, InterfaceDef, InterfaceMethodSig, check_extended_module,
    };

    let drawable = InterfaceDef {
        name: "Drawable".into(),
        methods: vec![
            InterfaceMethodSig {
                name: "area".into(),
                params: vec![Param {
                    name: "self".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("Self".into()),
                    span: sp(2, 13),
                }],
                ret_ty: Type::I64,
                span: sp(2, 5),
            },
            InterfaceMethodSig {
                name: "scale".into(),
                params: vec![
                    Param {
                        name: "self".into(),
                        mode: ParamMode::Inout,
                        ty: Type::Struct("Self".into()),
                        span: sp(3, 14),
                    },
                    Param {
                        name: "factor".into(),
                        mode: ParamMode::Let,
                        ty: Type::I64,
                        span: sp(3, 25),
                    },
                ],
                ret_ty: Type::Unit,
                span: sp(3, 5),
            },
        ],
        span: sp(1, 1),
    };

    // Impl omits `scale` and returns `i32` instead of `i64` for `area`.
    let bad_impl = ImplDef {
        interface_name: "Drawable".into(),
        target_type: "Box2D".into(),
        methods: vec![FnDef {
            name: "area".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("Box2D".into()),
                span: sp(10, 13),
            }],
            ret_ty: Type::I32,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![Stmt::Return {
                value: Some(lit_i32(42, 11)),
                span: sp(11, 9),
            }]),
            span: sp(10, 5),
        }],
        span: sp(9, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "bad_iface".into(),
            structs: vec![StructDef {
                name: "Box2D".into(),
                is_resilient: false,
                fields: vec![FieldDef {
                    name: "w".into(),
                    ty: Type::I64,
                    span: sp(6, 5),
                }],
                span: sp(5, 1),
            }],
            functions: vec![],
        },
        enums: vec![],
        interfaces: vec![drawable],
        impls: vec![bad_impl],
    };

    let report = check_extended_module(&ext);
    let e3006_count = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E3006MissingInterfaceMethod)
        .count();
    assert_eq!(
        e3006_count, 2,
        "expected 2 E3006 diagnostics (mismatched `area` return type + missing `scale`), got: {:?}",
        report.diagnostics
    );
    assert_eq!(
        DiagnosticCode::E3006MissingInterfaceMethod.as_str(),
        "E3006"
    );
}

#[test]
fn compile_pass_valid_interface_impl() {
    use fermix_check::{
        ExtendedModule, ImplDef, InterfaceDef, InterfaceMethodSig, check_extended_module,
    };

    let drawable = InterfaceDef {
        name: "Drawable".into(),
        methods: vec![InterfaceMethodSig {
            name: "area".into(),
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("Self".into()),
                span: sp(2, 13),
            }],
            ret_ty: Type::I64,
            span: sp(2, 5),
        }],
        span: sp(1, 1),
    };

    let ok_impl = ImplDef {
        interface_name: "Drawable".into(),
        target_type: "Box2D".into(),
        methods: vec![FnDef {
            name: "area".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("Box2D".into()),
                span: sp(10, 13),
            }],
            ret_ty: Type::I64,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![Stmt::Return {
                value: Some(Expr::Lit {
                    lit: Literal::I64(100),
                    span: sp(11, 16),
                }),
                span: sp(11, 9),
            }]),
            span: sp(10, 5),
        }],
        span: sp(9, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "ok_iface".into(),
            structs: vec![StructDef {
                name: "Box2D".into(),
                is_resilient: false,
                fields: vec![FieldDef {
                    name: "w".into(),
                    ty: Type::I64,
                    span: sp(6, 5),
                }],
                span: sp(5, 1),
            }],
            functions: vec![],
        },
        enums: vec![],
        interfaces: vec![drawable],
        impls: vec![ok_impl],
    };

    let report = check_extended_module(&ext);
    assert!(
        report.is_ok(),
        "expected valid interface impl to pass, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn v02_deterministic_drop_lifo_schedule_and_sink_exclusion() {
    use fermix_check::{ExtendedModule, ImplDef, V02ModuleMeta, check_extended_module_v02};

    let file_struct = StructDef {
        name: "FileHandle".into(),
        is_resilient: false,
        fields: vec![FieldDef {
            name: "fd".into(),
            ty: Type::I32,
            span: sp(2, 5),
        }],
        span: sp(1, 1),
    };
    let wrapper_struct = StructDef {
        name: "Session".into(),
        is_resilient: false,
        fields: vec![FieldDef {
            name: "file".into(),
            ty: Type::Struct("FileHandle".into()),
            span: sp(5, 5),
        }],
        span: sp(4, 1),
    };
    let drop_impl = ImplDef {
        interface_name: "Drop".into(),
        target_type: "FileHandle".into(),
        methods: vec![FnDef {
            name: "drop".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Sink,
                ty: Type::Struct("FileHandle".into()),
                span: sp(8, 13),
            }],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![]),
            span: sp(8, 5),
        }],
        span: sp(7, 1),
    };
    let consume_fn = FnDef {
        name: "consume".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "h".into(),
            mode: ParamMode::Sink,
            ty: Type::Struct("FileHandle".into()),
            span: sp(12, 12),
        }],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![]),
        span: sp(12, 1),
    };
    let work_fn = FnDef {
        name: "work".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "first".into(),
                mutable: false,
                ty: Some(Type::Struct("FileHandle".into())),
                value: Expr::StructInit {
                    struct_name: "FileHandle".into(),
                    fields: vec![(
                        "fd".into(),
                        Expr::Lit {
                            lit: Literal::I32(1),
                            span: sp(16, 30),
                        },
                    )],
                    span: sp(16, 20),
                },
                span: sp(16, 5),
            },
            Stmt::Let {
                name: "moved".into(),
                mutable: false,
                ty: Some(Type::Struct("FileHandle".into())),
                value: Expr::StructInit {
                    struct_name: "FileHandle".into(),
                    fields: vec![(
                        "fd".into(),
                        Expr::Lit {
                            lit: Literal::I32(2),
                            span: sp(17, 30),
                        },
                    )],
                    span: sp(17, 20),
                },
                span: sp(17, 5),
            },
            Stmt::Let {
                name: "sess".into(),
                mutable: false,
                ty: Some(Type::Struct("Session".into())),
                value: Expr::StructInit {
                    struct_name: "Session".into(),
                    fields: vec![(
                        "file".into(),
                        Expr::StructInit {
                            struct_name: "FileHandle".into(),
                            fields: vec![(
                                "fd".into(),
                                Expr::Lit {
                                    lit: Literal::I32(3),
                                    span: sp(18, 35),
                                },
                            )],
                            span: sp(18, 25),
                        },
                    )],
                    span: sp(18, 18),
                },
                span: sp(18, 5),
            },
            Stmt::Expr {
                expr: Expr::Call {
                    callee: "consume".into(),
                    args: vec![Arg {
                        mode: ArgMode::Sink,
                        expr: Expr::Place(Place::var("moved", sp(19, 18))),
                        span: sp(19, 13),
                    }],
                    span: sp(19, 5),
                },
                span: sp(19, 5),
            },
        ]),
        span: sp(15, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "drop_test".into(),
            structs: vec![file_struct, wrapper_struct],
            functions: vec![consume_fn, work_fn],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![drop_impl],
    };
    let report = check_extended_module_v02(&ext, &V02ModuleMeta::default());
    assert!(
        report.is_ok(),
        "unexpected errors: {:?}",
        report.diagnostics
    );
    assert!(report.types_with_drop.contains("FileHandle"));
    assert!(report.types_with_drop.contains("Session"));
    assert_eq!(
        report.drop_schedule.get("work"),
        Some(&vec![
            ("sess".to_string(), "Session".to_string()),
            ("first".to_string(), "FileHandle".to_string()),
        ])
    );
}

#[test]
fn v02_must_use_rejects_discarded_return_value() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let alloc_fn = FnDef {
        name: "make_token".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Lit {
                lit: Literal::I64(7),
                span: sp(2, 12),
            }),
            span: sp(2, 5),
        }]),
        span: sp(1, 1),
    };
    let caller = FnDef {
        name: "caller".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Expr {
            expr: Expr::Call {
                callee: "make_token".into(),
                args: vec![],
                span: sp(6, 5),
            },
            span: sp(6, 5),
        }]),
        span: sp(5, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "must_use_test".into(),
            structs: vec![],
            functions: vec![alloc_fn, caller],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let mut meta = V02ModuleMeta::default();
    meta.must_use_fns.insert("make_token".into());

    let report = check_extended_module_v02(&ext, &meta);
    assert!(
        report.has_error(DiagnosticCode::E2005UnusedMustUse),
        "expected E2005 for discarded @must_use call, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn v02_subscript_yield_and_non_escaping_projection_checks() {
    use fermix_check::{ExtendedModule, SubscriptDef, V02ModuleMeta, check_extended_module_v02};

    let good_sub = SubscriptDef {
        name: "at_mut".into(),
        params: vec![Param {
            name: "buf".into(),
            mode: ParamMode::Inout,
            ty: Type::Array {
                elem: Box::new(Type::I64),
                len: 4,
            },
            span: sp(1, 18),
        }],
        yield_mode: ParamMode::Inout,
        yield_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Yield {
            is_inout: true,
            value: Expr::Index {
                target: Box::new(Expr::Place(Place::var("buf", sp(2, 17)))),
                index: Box::new(Expr::Lit {
                    lit: Literal::Usize(0),
                    span: sp(2, 21),
                }),
                span: sp(2, 17),
            },
            span: sp(2, 5),
        }]),
        span: sp(1, 1),
    };

    let bad_escape_caller = FnDef {
        name: "bad_caller".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "arr".into(),
            mode: ParamMode::Inout,
            ty: Type::Array {
                elem: Box::new(Type::I64),
                len: 4,
            },
            span: sp(6, 15),
        }],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "escaped".into(),
                mutable: false,
                ty: None,
                value: Expr::Call {
                    callee: "at_mut".into(),
                    args: vec![Arg {
                        mode: ArgMode::Inout,
                        expr: Expr::Place(Place::var("arr", sp(7, 26))),
                        span: sp(7, 20),
                    }],
                    span: sp(7, 13),
                },
                span: sp(7, 5),
            },
            Stmt::Yield {
                is_inout: false,
                value: Expr::Lit {
                    lit: Literal::I64(1),
                    span: sp(8, 11),
                },
                span: sp(8, 5),
            },
        ]),
        span: sp(6, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "sub_test".into(),
            structs: vec![],
            functions: vec![bad_escape_caller],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let mut meta = V02ModuleMeta::default();
    meta.subscripts.push(good_sub);

    let report = check_extended_module_v02(&ext, &meta);
    assert!(
        report.has_error(DiagnosticCode::E1004InoutEscape),
        "expected E1004 when storing `-> inout` subscript projection, got: {:?}",
        report.diagnostics
    );
    assert!(
        report.has_error(DiagnosticCode::E1009InvalidYield),
        "expected E1009 when using `yield` inside regular `fn`, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn v02_dual_track_static_requires_vs_runtime_requires() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let strict_fn = FnDef {
        name: "must_be_pos".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "x".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(1, 16),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Gt,
                lhs: ContractTerm::Var("x".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(2, 11),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Place(Place::var("x", sp(3, 12)))),
            span: sp(3, 5),
        }]),
        span: sp(1, 1),
    };

    let unproven_caller = FnDef {
        name: "unproven".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "n".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(6, 13),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Call {
                callee: "must_be_pos".into(),
                args: vec![Arg {
                    mode: ArgMode::Let,
                    expr: Expr::Place(Place::var("n", sp(7, 24))),
                    span: sp(7, 24),
                }],
                span: sp(7, 12),
            }),
            span: sp(7, 5),
        }]),
        span: sp(6, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "static_contract_test".into(),
            structs: vec![],
            functions: vec![strict_fn, unproven_caller],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };

    // Regular `requires`: unproven degrades cleanly to RuntimeTrapRequired (no compile error).
    let dynamic_report = check_extended_module_v02(&ext, &V02ModuleMeta::default());
    assert!(
        dynamic_report.is_ok(),
        "regular `requires` should allow runtime trap, got: {:?}",
        dynamic_report.diagnostics
    );

    // `static requires`: unproven MUST fail compilation with E3007.
    let mut static_meta = V02ModuleMeta::default();
    static_meta
        .static_contract_clauses
        .insert(("must_be_pos".into(), 0));
    let static_report = check_extended_module_v02(&ext, &static_meta);
    assert!(
        static_report.has_error(DiagnosticCode::E3007StaticContractUnproven),
        "expected E3007 for unproven `static requires`, got: {:?}",
        static_report.diagnostics
    );
}

#[test]
fn v02_definition_site_generic_bounds_checked_before_monomorphization() {
    use fermix_check::{
        GenericCheckInput, GenericFnSpec, GenericInstantiationSite, GenericMethodCallSite,
        InterfaceDef, InterfaceMethodSig, check_generic_definitions,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let area_iface = InterfaceDef {
        name: "Area".into(),
        methods: vec![InterfaceMethodSig {
            name: "area".into(),
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("Self".into()),
                span: sp(2, 13),
            }],
            ret_ty: Type::I64,
            span: sp(2, 5),
        }],
        span: sp(1, 1),
    };

    let mut bounds = BTreeMap::new();
    bounds.insert("T".into(), vec![("Area".into(), sp(5, 25))]);

    // Uninstantiated generic calling an unbound method `.perimeter()` MUST fail with E3008.
    let bad_generic = GenericFnSpec {
        name: "measure_bad".into(),
        type_params: vec!["T".into()],
        bounds: bounds.clone(),
        method_calls: vec![
            GenericMethodCallSite {
                receiver_param: "x".into(),
                type_param: "T".into(),
                method_name: "area".into(),
                arg_count: 0,
                span: sp(6, 12),
            },
            GenericMethodCallSite {
                receiver_param: "x".into(),
                type_param: "T".into(),
                method_name: "perimeter".into(),
                arg_count: 0,
                span: sp(7, 12),
            },
        ],
        span: sp(5, 1),
    };

    let mut impl_pairs = BTreeSet::new();
    impl_pairs.insert(("Area".into(), "Square".into()));

    let input = GenericCheckInput {
        interfaces: vec![area_iface],
        impl_pairs,
        generic_fns: vec![bad_generic],
        instantiations: vec![GenericInstantiationSite {
            callee: "measure_bad".into(),
            concrete_type_args: vec!["NoArea".into()],
            span: sp(12, 5),
        }],
    };

    let report = check_generic_definitions(&input);
    let e3008_count = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E3008GenericBoundViolation)
        .count();
    assert_eq!(
        e3008_count, 2,
        "expected 2 E3008 errors (definition-site unbound method + bad instantiation), got: {:?}",
        report.diagnostics
    );
}

#[test]
fn stage1_break_continue_loop_depth_and_str_ffi() {
    // Valid: break/continue inside while and for, plus str passed to extern "C" fn(str) & (*u8)
    let ok_module = Module {
        name: "stage1_ok".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "strlen".into(),
                params: vec![Param {
                    name: "s".into(),
                    mode: ParamMode::Let,
                    ty: Type::Str,
                    span: sp(1, 1),
                }],
                ret_ty: Type::I64,
                using: vec![],
                where_clauses: vec![],
                abi: FnAbi::ExternC,
                body: None,
                span: sp(1, 1),
            },
            FnDef {
                name: "puts_raw".into(),
                params: vec![Param {
                    name: "s".into(),
                    mode: ParamMode::Let,
                    ty: Type::BorrowedRef {
                        mutable: false,
                        inner: Box::new(Type::I32),
                    },
                    span: sp(2, 1),
                }],
                ret_ty: Type::I32,
                using: vec![],
                where_clauses: vec![],
                abi: FnAbi::ExternC,
                body: None,
                span: sp(2, 1),
            },
            FnDef {
                name: "main".into(),
                params: vec![],
                ret_ty: Type::I32,
                using: vec![Capability::Ffi],
                where_clauses: vec![],
                abi: FnAbi::Fermix,
                body: Some(vec![
                    Stmt::While {
                        cond: Expr::Lit {
                            lit: Literal::Bool(true),
                            span: sp(4, 11),
                        },
                        body: vec![Stmt::If {
                            cond: Expr::Lit {
                                lit: Literal::Bool(false),
                                span: sp(5, 12),
                            },
                            then_branch: vec![Stmt::Continue { span: sp(6, 13) }],
                            else_branch: vec![Stmt::Break { span: sp(8, 13) }],
                            span: sp(5, 9),
                        }],
                        span: sp(4, 5),
                    },
                    Stmt::ForRange {
                        var: "i".into(),
                        start: Expr::Lit {
                            lit: Literal::I64(0),
                            span: sp(10, 14),
                        },
                        end: Expr::Lit {
                            lit: Literal::I64(5),
                            span: sp(10, 17),
                        },
                        body: vec![Stmt::Continue { span: sp(11, 9) }],
                        span: sp(10, 5),
                    },
                    Stmt::Let {
                        name: "n".into(),
                        mutable: false,
                        ty: Some(Type::I64),
                        value: Expr::Call {
                            callee: "strlen".into(),
                            args: vec![Arg {
                                mode: ArgMode::Let,
                                expr: Expr::Lit {
                                    lit: Literal::Str("fermix-stage1".into()),
                                    span: sp(13, 20),
                                },
                                span: sp(13, 20),
                            }],
                            span: sp(13, 13),
                        },
                        span: sp(13, 5),
                    },
                    Stmt::Let {
                        name: "rc".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::Call {
                            callee: "puts_raw".into(),
                            args: vec![Arg {
                                mode: ArgMode::Let,
                                expr: Expr::Lit {
                                    lit: Literal::Str("hello".into()),
                                    span: sp(14, 22),
                                },
                                span: sp(14, 22),
                            }],
                            span: sp(14, 13),
                        },
                        span: sp(14, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Lit {
                            lit: Literal::I32(0),
                            span: sp(15, 12),
                        }),
                        span: sp(15, 5),
                    },
                ]),
                span: sp(3, 1),
            },
        ],
    };
    let ok_report = check_module(&ok_module);
    assert!(
        ok_report.is_ok(),
        "expected valid loop control & str FFI to pass, got: {:?}",
        ok_report.diagnostics
    );

    // Invalid: break and continue outside any loop must emit E1010InvalidLoopControl
    let bad_module = Module {
        name: "stage1_bad".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "bad".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![
                Stmt::Break { span: sp(2, 5) },
                Stmt::Continue { span: sp(3, 5) },
            ]),
            span: sp(1, 1),
        }],
    };
    let bad_report = check_module(&bad_module);
    assert_eq!(bad_report.diagnostics.len(), 2);
    assert!(
        bad_report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E1010InvalidLoopControl),
        "expected E1010InvalidLoopControl, got: {:?}",
        bad_report.diagnostics
    );
}

#[test]
fn adr09_scoped_unsafe_requires_explicit_raw_capability() {
    // Valid: raw(Mem) inside a function declaring `using(Mem)`.
    let ok_mod = Module {
        name: "adr09_ok".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "kernel".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Mem],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![Stmt::RawBlock {
                caps: vec!["Mem".into()],
                body: vec![],
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let ok_report = check_module(&ok_mod);
    assert!(
        ok_report.is_ok(),
        "expected valid raw(Mem) with using(Mem) to pass, got: {:?}",
        ok_report.diagnostics
    );

    // Invalid 1: bare unscoped `raw { ... }` must fail with E2006.
    let unscoped_mod = Module {
        name: "adr09_unscoped".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "main".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Mem],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![Stmt::RawBlock {
                caps: vec![],
                body: vec![],
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let unscoped_report = check_module(&unscoped_mod);
    assert!(
        unscoped_report
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::E2006UnscopedRaw),
        "expected E2006UnscopedUnsafe, got: {:?}",
        unscoped_report.diagnostics
    );

    // Invalid 2: `raw(Mem)` in `main` without `using(Mem)` must fail with E2007.
    let missing_cap_mod = Module {
        name: "adr09_missing".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "main".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![Stmt::RawBlock {
                caps: vec!["Mem".into()],
                body: vec![],
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let missing_report = check_module(&missing_cap_mod);
    assert!(
        missing_report
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::E2007MissingRawCapability),
        "expected E2007MissingRawCapability, got: {:?}",
        missing_report.diagnostics
    );
}

// ============================================================================
// Bitwise & Shift Operators vs. Logical Operators
// ============================================================================

#[test]
fn pass_bitwise_and_shift_ops_on_signed_and_unsigned_integers() {
    let module = Module {
        name: "bitwise_pass".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "bitops_i32".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Let,
                        ty: Type::I32,
                        span: sp(1, 15),
                    },
                    Param {
                        name: "b".into(),
                        mode: ParamMode::Let,
                        ty: Type::I32,
                        span: sp(1, 25),
                    },
                ],
                ret_ty: Type::I32,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "c_and".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::Binary {
                            op: BinOp::BitAnd,
                            lhs: Box::new(var("a", 2, 10)),
                            rhs: Box::new(var("b", 2, 14)),
                            span: sp(2, 10),
                        },
                        span: sp(2, 5),
                    },
                    Stmt::Let {
                        name: "c_or".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::Binary {
                            op: BinOp::BitOr,
                            lhs: Box::new(var("c_and", 3, 10)),
                            rhs: Box::new(var("b", 3, 18)),
                            span: sp(3, 10),
                        },
                        span: sp(3, 5),
                    },
                    Stmt::Let {
                        name: "c_xor".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::Binary {
                            op: BinOp::BitXor,
                            lhs: Box::new(var("c_or", 4, 10)),
                            rhs: Box::new(var("a", 4, 17)),
                            span: sp(4, 10),
                        },
                        span: sp(4, 5),
                    },
                    Stmt::Let {
                        name: "c_shl".into(),
                        mutable: false,
                        ty: Some(Type::I32),
                        value: Expr::Binary {
                            op: BinOp::Shl,
                            lhs: Box::new(var("c_xor", 5, 10)),
                            rhs: Box::new(lit_i32(2, 5)),
                            span: sp(5, 10),
                        },
                        span: sp(5, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Binary {
                            op: BinOp::Shr,
                            lhs: Box::new(var("c_shl", 6, 12)),
                            rhs: Box::new(lit_i32(1, 6)),
                            span: sp(6, 12),
                        }),
                        span: sp(6, 5),
                    },
                ]),
                span: sp(1, 1),
            },
            FnDef {
                name: "bitops_i64".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "x".into(),
                        mode: ParamMode::Let,
                        ty: Type::I64,
                        span: sp(10, 15),
                    },
                    Param {
                        name: "y".into(),
                        mode: ParamMode::Let,
                        ty: Type::I64,
                        span: sp(10, 25),
                    },
                ],
                ret_ty: Type::I64,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "masked".into(),
                        mutable: false,
                        ty: Some(Type::I64),
                        value: Expr::Binary {
                            op: BinOp::BitAnd,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::BitXor,
                                lhs: Box::new(var("x", 11, 10)),
                                rhs: Box::new(var("y", 11, 14)),
                                span: sp(11, 10),
                            }),
                            rhs: Box::new(Expr::Binary {
                                op: BinOp::BitOr,
                                lhs: Box::new(var("x", 11, 20)),
                                rhs: Box::new(var("y", 11, 24)),
                                span: sp(11, 20),
                            }),
                            span: sp(11, 10),
                        },
                        span: sp(11, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Binary {
                            op: BinOp::Shr,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::Shl,
                                lhs: Box::new(var("masked", 12, 12)),
                                rhs: Box::new(lit_i32(4, 12)),
                                span: sp(12, 12),
                            }),
                            rhs: Box::new(lit_usize(2, 12)),
                            span: sp(12, 12),
                        }),
                        span: sp(12, 5),
                    },
                ]),
                span: sp(10, 1),
            },
            FnDef {
                name: "bitops_usize".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "u".into(),
                        mode: ParamMode::Let,
                        ty: Type::Usize,
                        span: sp(20, 15),
                    },
                    Param {
                        name: "v".into(),
                        mode: ParamMode::Let,
                        ty: Type::Usize,
                        span: sp(20, 27),
                    },
                ],
                ret_ty: Type::Usize,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "combined".into(),
                        mutable: false,
                        ty: Some(Type::Usize),
                        value: Expr::Binary {
                            op: BinOp::BitOr,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::BitAnd,
                                lhs: Box::new(var("u", 21, 10)),
                                rhs: Box::new(var("v", 21, 14)),
                                span: sp(21, 10),
                            }),
                            rhs: Box::new(Expr::Binary {
                                op: BinOp::BitXor,
                                lhs: Box::new(var("u", 21, 20)),
                                rhs: Box::new(var("v", 21, 24)),
                                span: sp(21, 20),
                            }),
                            span: sp(21, 10),
                        },
                        span: sp(21, 5),
                    },
                    Stmt::Return {
                        value: Some(Expr::Binary {
                            op: BinOp::Shl,
                            lhs: Box::new(Expr::Binary {
                                op: BinOp::Shr,
                                lhs: Box::new(var("combined", 22, 12)),
                                rhs: Box::new(lit_usize(1, 22)),
                                span: sp(22, 12),
                            }),
                            rhs: Box::new(lit_usize(3, 22)),
                            span: sp(22, 12),
                        }),
                        span: sp(22, 5),
                    },
                ]),
                span: sp(20, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "expected bitwise & shift ops on integers to pass, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn compile_fail_bitwise_and_shift_type_mismatches() {
    let module = Module {
        name: "bitwise_mismatch".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "bad_bitwise".into(),
            abi: FnAbi::Fermix,
            params: vec![
                Param {
                    name: "a".into(),
                    mode: ParamMode::Let,
                    ty: Type::I32,
                    span: sp(1, 15),
                },
                Param {
                    name: "b".into(),
                    mode: ParamMode::Let,
                    ty: Type::I64,
                    span: sp(1, 25),
                },
                Param {
                    name: "flag".into(),
                    mode: ParamMode::Let,
                    ty: Type::Bool,
                    span: sp(1, 35),
                },
                Param {
                    name: "f".into(),
                    mode: ParamMode::Let,
                    ty: Type::F64,
                    span: sp(1, 48),
                },
            ],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                // i32 & i64 -> E1006
                Stmt::Expr {
                    expr: Expr::Binary {
                        op: BinOp::BitAnd,
                        lhs: Box::new(var("a", 2, 5)),
                        rhs: Box::new(var("b", 2, 9)),
                        span: sp(2, 5),
                    },
                    span: sp(2, 5),
                },
                // i32 | bool -> E1006
                Stmt::Expr {
                    expr: Expr::Binary {
                        op: BinOp::BitOr,
                        lhs: Box::new(var("a", 3, 5)),
                        rhs: Box::new(var("flag", 3, 9)),
                        span: sp(3, 5),
                    },
                    span: sp(3, 5),
                },
                // f64 ^ f64 -> E1006
                Stmt::Expr {
                    expr: Expr::Binary {
                        op: BinOp::BitXor,
                        lhs: Box::new(var("f", 4, 5)),
                        rhs: Box::new(var("f", 4, 9)),
                        span: sp(4, 5),
                    },
                    span: sp(4, 5),
                },
                // i32 << bool -> E1006
                Stmt::Expr {
                    expr: Expr::Binary {
                        op: BinOp::Shl,
                        lhs: Box::new(var("a", 5, 5)),
                        rhs: Box::new(var("flag", 5, 10)),
                        span: sp(5, 5),
                    },
                    span: sp(5, 5),
                },
                // bool >> i32 -> E1006
                Stmt::Expr {
                    expr: Expr::Binary {
                        op: BinOp::Shr,
                        lhs: Box::new(var("flag", 6, 5)),
                        rhs: Box::new(var("a", 6, 13)),
                        span: sp(6, 5),
                    },
                    span: sp(6, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        5,
        "expected 5 E1006 errors for bitwise/shift mismatches, got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E1006TypeMismatch),
        "expected all diagnostics to be E1006TypeMismatch, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn compile_fail_logical_and_or_still_reject_integers() {
    let module = Module {
        name: "logical_int_reject".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "bad_logical".into(),
            abi: FnAbi::Fermix,
            params: vec![
                Param {
                    name: "a".into(),
                    mode: ParamMode::Let,
                    ty: Type::I32,
                    span: sp(1, 15),
                },
                Param {
                    name: "b".into(),
                    mode: ParamMode::Let,
                    ty: Type::I32,
                    span: sp(1, 25),
                },
            ],
            ret_ty: Type::Bool,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "x".into(),
                    mutable: false,
                    ty: Some(Type::Bool),
                    value: Expr::Binary {
                        op: BinOp::And,
                        lhs: Box::new(var("a", 2, 10)),
                        rhs: Box::new(var("b", 2, 15)),
                        span: sp(2, 10),
                    },
                    span: sp(2, 5),
                },
                Stmt::Return {
                    value: Some(Expr::Binary {
                        op: BinOp::Or,
                        lhs: Box::new(var("a", 3, 12)),
                        rhs: Box::new(var("b", 3, 17)),
                        span: sp(3, 12),
                    }),
                    span: sp(3, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        2,
        "expected 2 E1006 errors for logical && and || on integers, got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E1006TypeMismatch),
        "expected E1006TypeMismatch for logical ops on integers, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn adr12_spawn_capability_enforcement() {
    // 1. `spawn`, `fmx_thread_spawn_i64`, and `parallel` without `using(Spawn)` trigger E5002
    //    even inside `main` (Spawn is NEVER implicitly granted).
    let missing_spawn = Module {
        name: "adr12_missing_spawn".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "main".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::I32,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "spawn".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: Expr::Lit {
                                lit: Literal::I64(1),
                                span: sp(2, 11),
                            },
                            span: sp(2, 11),
                        }],
                        span: sp(2, 5),
                    },
                    span: sp(2, 5),
                },
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "fmx_thread_spawn_i64".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: Expr::Lit {
                                lit: Literal::I64(2),
                                span: sp(3, 26),
                            },
                            span: sp(3, 26),
                        }],
                        span: sp(3, 5),
                    },
                    span: sp(3, 5),
                },
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "parallel".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: Expr::Lit {
                                lit: Literal::I64(3),
                                span: sp(4, 14),
                            },
                            span: sp(4, 14),
                        }],
                        span: sp(4, 5),
                    },
                    span: sp(4, 5),
                },
                Stmt::Return {
                    value: Some(Expr::Lit {
                        lit: Literal::I32(0),
                        span: sp(5, 12),
                    }),
                    span: sp(5, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };

    let report = check_module(&missing_spawn);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        3,
        "expected 3 E5002 errors, got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E5002MissingSpawnCapability),
        "expected all diagnostics to be E5002MissingSpawnCapability, got: {:?}",
        report.diagnostics
    );

    // 2. With `using(Spawn)`, all three thread-spawning calls succeed.
    let mut with_spawn = missing_spawn;
    with_spawn.name = "adr12_with_spawn".into();
    with_spawn.functions[0].using = vec![Capability::Spawn];

    let ok_report = check_module(&with_spawn);
    assert!(
        ok_report.is_ok(),
        "expected calls with using(Spawn) to pass, got: {:?}",
        ok_report.diagnostics
    );
}

#[test]
fn adr12_mvs_auto_send_enforcement() {
    let structs = vec![
        StructDef {
            name: "PurePoint".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "x".into(),
                    ty: Type::I64,
                    span: sp(1, 5),
                },
                FieldDef {
                    name: "y".into(),
                    ty: Type::I64,
                    span: sp(2, 5),
                },
            ],
            span: sp(1, 1),
        },
        StructDef {
            name: "RawMutBuf".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "ptr".into(),
                ty: Type::RawPtr {
                    mutable: true,
                    inner: Box::new(Type::I32),
                },
                span: sp(5, 5),
            }],
            span: sp(5, 1),
        },
        StructDef {
            name: "RawConstBuf".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "ptr".into(),
                ty: Type::RawPtr {
                    mutable: false,
                    inner: Box::new(Type::I32),
                },
                span: sp(8, 5),
            }],
            span: sp(8, 1),
        },
        StructDef {
            name: "TransitiveNonSend".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "inner".into(),
                ty: Type::Struct("RawMutBuf".into()),
                span: sp(11, 5),
            }],
            span: sp(11, 1),
        },
    ];

    // 1. Pure value struct is auto-Send across `spawn` and `channel_send`.
    let send_ok = Module {
        name: "adr12_send_ok".into(),
        structs: structs.clone(),
        functions: vec![FnDef {
            name: "send_pure".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "pt".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("PurePoint".into()),
                span: sp(15, 14),
            }],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "spawn".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("pt", 16, 11),
                            span: sp(16, 11),
                        }],
                        span: sp(16, 5),
                    },
                    span: sp(16, 5),
                },
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "channel_send".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("pt", 17, 18),
                            span: sp(17, 18),
                        }],
                        span: sp(17, 5),
                    },
                    span: sp(17, 5),
                },
            ]),
            span: sp(15, 1),
        }],
    };
    let ok_report = check_module(&send_ok);
    assert!(
        ok_report.is_ok(),
        "expected pure value struct to be auto-Send, got: {:?}",
        ok_report.diagnostics
    );

    // 2. Direct `*var u8`, `*u8`, and transitive raw-pointer structs trigger E5001.
    let send_err = Module {
        name: "adr12_send_err".into(),
        structs,
        functions: vec![FnDef {
            name: "send_raw".into(),
            abi: FnAbi::Fermix,
            params: vec![
                Param {
                    name: "m".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("RawMutBuf".into()),
                    span: sp(20, 13),
                },
                Param {
                    name: "c".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("RawConstBuf".into()),
                    span: sp(20, 28),
                },
                Param {
                    name: "t".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("TransitiveNonSend".into()),
                    span: sp(20, 45),
                },
            ],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "spawn".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("m", 21, 11),
                            span: sp(21, 11),
                        }],
                        span: sp(21, 5),
                    },
                    span: sp(21, 5),
                },
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "channel_send".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("c", 22, 18),
                            span: sp(22, 18),
                        }],
                        span: sp(22, 5),
                    },
                    span: sp(22, 5),
                },
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "fmx_thread_spawn_i64".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("t", 23, 26),
                            span: sp(23, 26),
                        }],
                        span: sp(23, 5),
                    },
                    span: sp(23, 5),
                },
            ]),
            span: sp(20, 1),
        }],
    };
    let err_report = check_module(&send_err);
    assert!(!err_report.is_ok());
    assert_eq!(
        err_report.error_count(),
        3,
        "expected 3 E5001 errors, got: {:?}",
        err_report.diagnostics
    );
    assert!(
        err_report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E5001NonSendThreadTransfer),
        "expected all diagnostics to be E5001NonSendThreadTransfer, got: {:?}",
        err_report.diagnostics
    );
}

// ============================================================================
// Bitwise Mask Interval Narrowing (`where static requires`)
// ============================================================================

#[test]
fn static_requires_bitwise_mask_narrowing_positive() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let lit64 = |v: i64, line: usize| Expr::Lit {
        lit: Literal::I64(v),
        span: sp(line, 5),
    };
    let bin = |op: BinOp, lhs: Expr, rhs: Expr, line: usize| Expr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span: sp(line, 5),
    };

    // pack_header(ver: i64) where static requires ver > 0 && ver <= 8
    let pack_header = FnDef {
        name: "pack_header".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(1, 16),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Gt,
                    lhs: ContractTerm::Var("ver".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(2, 11),
            },
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Le,
                    lhs: ContractTerm::Var("ver".into()),
                    rhs: ContractTerm::Int(8),
                },
                span: sp(3, 11),
            },
        ],
        body: Some(vec![Stmt::Return {
            value: Some(var("ver", 4, 12)),
            span: sp(4, 5),
        }]),
        span: sp(1, 1),
    };

    // byte_sink(b: i64) where static requires b >= 0 && b <= 255
    let byte_sink = FnDef {
        name: "byte_sink".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "b".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(6, 14),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Ge,
                    lhs: ContractTerm::Var("b".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(7, 11),
            },
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Le,
                    lhs: ContractTerm::Var("b".into()),
                    rhs: ContractTerm::Int(255),
                },
                span: sp(8, 11),
            },
        ],
        body: Some(vec![Stmt::Return {
            value: Some(var("b", 9, 12)),
            span: sp(9, 5),
        }]),
        span: sp(6, 1),
    };

    // small_sink(v: i64) where static requires v >= 0 && v <= 3
    let small_sink = FnDef {
        name: "small_sink".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "v".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(11, 15),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Ge,
                    lhs: ContractTerm::Var("v".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(12, 11),
            },
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Le,
                    lhs: ContractTerm::Var("v".into()),
                    rhs: ContractTerm::Int(3),
                },
                span: sp(13, 11),
            },
        ],
        body: Some(vec![Stmt::Return {
            value: Some(var("v", 14, 12)),
            span: sp(14, 5),
        }]),
        span: sp(11, 1),
    };

    // shift_sink(s: i64) where static requires s >= 0 && s <= 31
    let shift_sink = FnDef {
        name: "shift_sink".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "s".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(16, 15),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Ge,
                    lhs: ContractTerm::Var("s".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(17, 11),
            },
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Le,
                    lhs: ContractTerm::Var("s".into()),
                    rhs: ContractTerm::Int(31),
                },
                span: sp(18, 11),
            },
        ],
        body: Some(vec![Stmt::Return {
            value: Some(var("s", 19, 12)),
            span: sp(19, 5),
        }]),
        span: sp(16, 1),
    };

    // Caller with unbounded `i: i64` and non-negative bounded `x: i64` (0 <= x <= 3).
    // No `if` guards anywhere: every call must be proven statically.
    let caller = FnDef {
        name: "caller".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "i".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(21, 11),
            },
            Param {
                name: "x".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(21, 20),
            },
        ],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Ge,
                    lhs: ContractTerm::Var("x".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(22, 11),
            },
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Le,
                    lhs: ContractTerm::Var("x".into()),
                    rhs: ContractTerm::Int(3),
                },
                span: sp(22, 22),
            },
        ],
        body: Some(vec![
            // let ver: i64 = (i & 7) + 1; -> [1, 8]
            Stmt::Let {
                name: "ver".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: bin(
                    BinOp::Add,
                    bin(BinOp::BitAnd, var("i", 24, 21), lit64(7, 24), 24),
                    lit64(1, 24),
                    24,
                ),
                span: sp(24, 5),
            },
            Stmt::Expr {
                expr: Expr::Call {
                    callee: "pack_header".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 25, 17),
                        span: sp(25, 17),
                    }],
                    span: sp(25, 5),
                },
                span: sp(25, 5),
            },
            // Symmetric: let ver_sym: i64 = (7 & i) + 1; -> [1, 8]
            Stmt::Let {
                name: "ver_sym".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: bin(
                    BinOp::Add,
                    bin(BinOp::BitAnd, lit64(7, 26), var("i", 26, 29), 26),
                    lit64(1, 26),
                    26,
                ),
                span: sp(26, 5),
            },
            Stmt::Expr {
                expr: Expr::Call {
                    callee: "pack_header".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver_sym", 27, 17),
                        span: sp(27, 17),
                    }],
                    span: sp(27, 5),
                },
                span: sp(27, 5),
            },
            // BitOr on non-negative masked value: (i & 7) | 1 -> [1, 7]
            Stmt::Let {
                name: "ver_or".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: bin(
                    BinOp::BitOr,
                    bin(BinOp::BitAnd, var("i", 28, 22), lit64(7, 28), 28),
                    lit64(1, 28),
                    28,
                ),
                span: sp(28, 5),
            },
            Stmt::Expr {
                expr: Expr::Call {
                    callee: "pack_header".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver_or", 29, 17),
                        span: sp(29, 17),
                    }],
                    span: sp(29, 5),
                },
                span: sp(29, 5),
            },
            // i & 255 -> [0, 255]
            Stmt::Let {
                name: "byte_val".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: bin(BinOp::BitAnd, var("i", 30, 24), lit64(255, 30), 30),
                span: sp(30, 5),
            },
            Stmt::Expr {
                expr: Expr::Call {
                    callee: "byte_sink".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("byte_val", 31, 15),
                        span: sp(31, 15),
                    }],
                    span: sp(31, 5),
                },
                span: sp(31, 5),
            },
            // Tightening when x >= 0: x in [0, 3], x & 7 -> [0, min(3, 7)] = [0, 3]
            Stmt::Let {
                name: "tight".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: bin(BinOp::BitAnd, var("x", 32, 21), lit64(7, 32), 32),
                span: sp(32, 5),
            },
            Stmt::Expr {
                expr: Expr::Call {
                    callee: "small_sink".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("tight", 33, 16),
                        span: sp(33, 16),
                    }],
                    span: sp(33, 5),
                },
                span: sp(33, 5),
            },
            // Right shift on non-negative masked value: (i & 255) >> 3 -> [0, 31]
            Stmt::Let {
                name: "shifted".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: bin(BinOp::Shr, var("byte_val", 34, 23), lit64(3, 34), 34),
                span: sp(34, 5),
            },
            Stmt::Return {
                value: Some(Expr::Call {
                    callee: "shift_sink".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("shifted", 35, 23),
                        span: sp(35, 23),
                    }],
                    span: sp(35, 12),
                }),
                span: sp(35, 5),
            },
        ]),
        span: sp(21, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "bitwise_mask_positive".into(),
            structs: vec![],
            functions: vec![pack_header, byte_sink, small_sink, shift_sink, caller],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };

    let mut meta = V02ModuleMeta::default();
    for callee in ["pack_header", "byte_sink", "small_sink", "shift_sink"] {
        meta.static_contract_clauses.insert((callee.into(), 0));
        meta.static_contract_clauses.insert((callee.into(), 1));
    }

    let report = check_extended_module_v02(&ext, &meta);
    assert!(
        report.is_ok(),
        "expected all bitwise-narrowed `where static requires` calls to pass without guards, got: {:?}",
        report.diagnostics
    );
    assert!(
        !report.contracts.is_empty()
            && report
                .contracts
                .iter()
                .all(|c| c.verdict == ContractVerdict::StaticallyProven),
        "expected every contract verdict to be StaticallyProven, got: {:?}",
        report.contracts
    );
}

#[test]
fn static_requires_bitwise_mask_narrowing_negative_soundness() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let lit64 = |v: i64, line: usize| Expr::Lit {
        lit: Literal::I64(v),
        span: sp(line, 5),
    };
    let bin = |op: BinOp, lhs: Expr, rhs: Expr, line: usize| Expr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span: sp(line, 5),
    };

    let pack_header = FnDef {
        name: "pack_header".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(1, 16),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Gt,
                lhs: ContractTerm::Var("ver".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(2, 11),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(var("ver", 3, 12)),
            span: sp(3, 5),
        }]),
        span: sp(1, 1),
    };

    // Case 1: (i & -1) + 1 — negative mask does not clear the sign bit -> MUST fail E3007.
    // Case 2: i & -8 — negative mask -> MUST fail E3007.
    // Case 3: i & 7 — non-negative [0, 7] can still be 0 -> MUST fail E3007 for `ver > 0`.
    let cases = [
        (
            "neg_mask_minus_one_plus_one",
            bin(
                BinOp::Add,
                bin(BinOp::BitAnd, var("i", 10, 15), lit64(-1, 10), 10),
                lit64(1, 10),
                10,
            ),
        ),
        (
            "neg_mask_minus_eight",
            bin(BinOp::BitAnd, var("i", 10, 15), lit64(-8, 10), 10),
        ),
        (
            "zero_possible_mask_seven",
            bin(BinOp::BitAnd, var("i", 10, 15), lit64(7, 10), 10),
        ),
    ];

    for (name, expr) in cases {
        let caller = FnDef {
            name: format!("bad_{name}"),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "i".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(9, 11),
            }],
            ret_ty: Type::I64,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "ver".into(),
                    mutable: false,
                    ty: Some(Type::I64),
                    value: expr,
                    span: sp(10, 5),
                },
                Stmt::Return {
                    value: Some(Expr::Call {
                        callee: "pack_header".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("ver", 11, 24),
                            span: sp(11, 24),
                        }],
                        span: sp(11, 12),
                    }),
                    span: sp(11, 5),
                },
            ]),
            span: sp(9, 1),
        };

        let ext = ExtendedModule {
            module: Module {
                name: format!("bitwise_mask_neg_{name}"),
                structs: vec![],
                functions: vec![pack_header.clone(), caller],
            },
            enums: vec![],
            interfaces: vec![],
            impls: vec![],
        };

        let mut meta = V02ModuleMeta::default();
        meta.static_contract_clauses
            .insert(("pack_header".into(), 0));

        let report = check_extended_module_v02(&ext, &meta);
        assert!(
            report.has_error(DiagnosticCode::E3007StaticContractUnproven),
            "case `{name}`: expected E3007StaticContractUnproven, got: {:?}",
            report.diagnostics
        );
    }
}

// ============================================================================
// PR #14: ADR-12 Concurrency Hardening (Send, Sync Primitives, Sink, Parallel)
// ============================================================================

#[test]
fn adr12_non_send_heap_containers_rejected_across_chan_send_and_spawn_callees() {
    let structs = vec![
        StructDef {
            name: "String".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "ptr".into(),
                    ty: Type::RawPtr {
                        mutable: true,
                        inner: Box::new(Type::I32),
                    },
                    span: sp(1, 5),
                },
                FieldDef {
                    name: "len".into(),
                    ty: Type::I64,
                    span: sp(2, 5),
                },
            ],
            span: sp(1, 1),
        },
        StructDef {
            name: "VecI64".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "data".into(),
                    ty: Type::RawPtr {
                        mutable: true,
                        inner: Box::new(Type::I64),
                    },
                    span: sp(4, 5),
                },
                FieldDef {
                    name: "len".into(),
                    ty: Type::I64,
                    span: sp(5, 5),
                },
            ],
            span: sp(4, 1),
        },
        StructDef {
            name: "ChannelI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "handle".into(),
                ty: Type::I64,
                span: sp(7, 5),
            }],
            span: sp(7, 1),
        },
    ];

    let module = Module {
        name: "adr12_non_send_containers".into(),
        structs,
        functions: vec![
            FnDef {
                name: "dispatch_task".into(),
                abi: FnAbi::Fermix,
                params: vec![Param {
                    name: "payload".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("VecI64".into()),
                    span: sp(10, 18),
                }],
                ret_ty: Type::Unit,
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: Some(vec![]),
                span: sp(10, 1),
            },
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "ch".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("ChannelI64".into()),
                        span: sp(12, 9),
                    },
                    Param {
                        name: "s".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("String".into()),
                        span: sp(12, 25),
                    },
                    Param {
                        name: "v".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("VecI64".into()),
                        span: sp(12, 37),
                    },
                    Param {
                        name: "v2".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("VecI64".into()),
                        span: sp(12, 50),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: Some(vec![
                    // 1. chan_send(ch, s) -> E5001 on String
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "chan_send".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("ch", 13, 15),
                                    span: sp(13, 15),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("s", 13, 19),
                                    span: sp(13, 19),
                                },
                            ],
                            span: sp(13, 5),
                        },
                        span: sp(13, 5),
                    },
                    // 2. fmx_chan_send(ch, v) -> E5001 on VecI64
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "fmx_chan_send".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("ch", 14, 19),
                                    span: sp(14, 19),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("v", 14, 23),
                                    span: sp(14, 23),
                                },
                            ],
                            span: sp(14, 5),
                        },
                        span: sp(14, 5),
                    },
                    // 3. Declared `using(Spawn)` callee dispatch_task(v2) -> E5001 on VecI64
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "dispatch_task".into(),
                            args: vec![Arg {
                                mode: ArgMode::Let,
                                expr: var("v2", 15, 19),
                                span: sp(15, 19),
                            }],
                            span: sp(15, 5),
                        },
                        span: sp(15, 5),
                    },
                ]),
                span: sp(12, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        3,
        "expected 3 E5001 errors (chan_send, fmx_chan_send, using(Spawn) callee), got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E5001NonSendThreadTransfer),
        "expected all errors to be E5001, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn adr12_mutex_guard_is_non_send_across_threads() {
    let module = Module {
        name: "adr12_mutex_guard_non_send".into(),
        structs: vec![
            StructDef {
                name: "MutexGuardI64".into(),
                is_resilient: false,
                fields: vec![FieldDef {
                    name: "handle".into(),
                    ty: Type::I64,
                    span: sp(1, 5),
                }],
                span: sp(1, 1),
            },
            StructDef {
                name: "MutexGuard[i64]".into(),
                is_resilient: false,
                fields: vec![FieldDef {
                    name: "handle".into(),
                    ty: Type::I64,
                    span: sp(3, 5),
                }],
                span: sp(3, 1),
            },
        ],
        functions: vec![FnDef {
            name: "send_guards".into(),
            abi: FnAbi::Fermix,
            params: vec![
                Param {
                    name: "g1".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("MutexGuardI64".into()),
                    span: sp(6, 16),
                },
                Param {
                    name: "g2".into(),
                    mode: ParamMode::Let,
                    ty: Type::Struct("MutexGuard[i64]".into()),
                    span: sp(6, 36),
                },
            ],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "spawn".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("g1", 7, 11),
                            span: sp(7, 11),
                        }],
                        span: sp(7, 5),
                    },
                    span: sp(7, 5),
                },
                Stmt::Expr {
                    expr: Expr::Call {
                        callee: "chan_send".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("g2", 8, 15),
                            span: sp(8, 15),
                        }],
                        span: sp(8, 5),
                    },
                    span: sp(8, 5),
                },
            ]),
            span: sp(6, 1),
        }],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        2,
        "expected 2 E5001 errors for MutexGuardI64 and MutexGuard[i64], got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E5001NonSendThreadTransfer),
        "expected all errors to be E5001, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn adr12_audited_sync_primitives_are_send_and_spawn_fn_ptr_is_excluded() {
    let structs = vec![
        StructDef {
            name: "AtomicI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "raw".into(),
                ty: Type::RawPtr {
                    mutable: true,
                    inner: Box::new(Type::I64),
                },
                span: sp(1, 5),
            }],
            span: sp(1, 1),
        },
        StructDef {
            name: "MutexI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "raw".into(),
                ty: Type::RawPtr {
                    mutable: true,
                    inner: Box::new(Type::I64),
                },
                span: sp(3, 5),
            }],
            span: sp(3, 1),
        },
        StructDef {
            name: "ChannelI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "raw".into(),
                ty: Type::RawPtr {
                    mutable: true,
                    inner: Box::new(Type::I64),
                },
                span: sp(5, 5),
            }],
            span: sp(5, 1),
        },
        StructDef {
            name: "JoinHandle".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "handle".into(),
                ty: Type::I64,
                span: sp(7, 5),
            }],
            span: sp(7, 1),
        },
        StructDef {
            name: "Mutex[i64]".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "raw".into(),
                ty: Type::RawPtr {
                    mutable: true,
                    inner: Box::new(Type::I64),
                },
                span: sp(9, 5),
            }],
            span: sp(9, 1),
        },
    ];

    let module = Module {
        name: "adr12_sync_send_ok".into(),
        structs,
        functions: vec![
            FnDef {
                name: "spawn_atomic".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "fn_ptr".into(),
                        mode: ParamMode::Let,
                        ty: Type::RawPtr {
                            mutable: false,
                            inner: Box::new(Type::I32),
                        },
                        span: sp(12, 17),
                    },
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("AtomicI64".into()),
                        span: sp(12, 32),
                    },
                ],
                ret_ty: Type::Struct("JoinHandle".into()),
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: None,
                span: sp(12, 1),
            },
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![
                    Param {
                        name: "worker".into(),
                        mode: ParamMode::Let,
                        ty: Type::RawPtr {
                            mutable: false,
                            inner: Box::new(Type::I32),
                        },
                        span: sp(14, 9),
                    },
                    Param {
                        name: "a".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("AtomicI64".into()),
                        span: sp(14, 24),
                    },
                    Param {
                        name: "m".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("MutexI64".into()),
                        span: sp(14, 38),
                    },
                    Param {
                        name: "ch".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("ChannelI64".into()),
                        span: sp(14, 51),
                    },
                    Param {
                        name: "gm".into(),
                        mode: ParamMode::Let,
                        ty: Type::Struct("Mutex[i64]".into()),
                        span: sp(14, 67),
                    },
                ],
                ret_ty: Type::Unit,
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: Some(vec![
                    // Declared spawn_atomic(worker, a) twice (AtomicI64 is Send & Copy handle; fn_ptr excluded)
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "spawn_atomic".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("worker", 15, 18),
                                    span: sp(15, 18),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("a", 15, 26),
                                    span: sp(15, 26),
                                },
                            ],
                            span: sp(15, 5),
                        },
                        span: sp(15, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "spawn_atomic".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("worker", 16, 18),
                                    span: sp(16, 18),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("a", 16, 26),
                                    span: sp(16, 26),
                                },
                            ],
                            span: sp(16, 5),
                        },
                        span: sp(16, 5),
                    },
                    // Undeclared spawn_mutex(worker, m), spawn_chan(worker, ch), chan_send(ch, gm)
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "spawn_mutex".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("worker", 17, 17),
                                    span: sp(17, 17),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("m", 17, 25),
                                    span: sp(17, 25),
                                },
                            ],
                            span: sp(17, 5),
                        },
                        span: sp(17, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "spawn_chan".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("worker", 18, 16),
                                    span: sp(18, 16),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("ch", 18, 24),
                                    span: sp(18, 24),
                                },
                            ],
                            span: sp(18, 5),
                        },
                        span: sp(18, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "chan_send".into(),
                            args: vec![
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("ch", 19, 15),
                                    span: sp(19, 15),
                                },
                                Arg {
                                    mode: ArgMode::Let,
                                    expr: var("gm", 19, 19),
                                    span: sp(19, 19),
                                },
                            ],
                            span: sp(19, 5),
                        },
                        span: sp(19, 5),
                    },
                ]),
                span: sp(14, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(
        report.is_ok(),
        "expected audited sync primitives to be Send and spawn fn_ptr excluded, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn adr12_use_after_sink_across_thread_transfer_rejected_with_e1002() {
    let module = Module {
        name: "adr12_uam_thread_transfer".into(),
        structs: vec![],
        functions: vec![
            // 1. Explicit `sink` on undeclared `spawn` followed by reuse -> E1002
            FnDef {
                name: "bad_spawn_sink".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::I64,
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "x".into(),
                        mutable: false,
                        ty: Some(Type::I64),
                        value: Expr::Lit {
                            lit: Literal::I64(42),
                            span: sp(2, 13),
                        },
                        span: sp(2, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "spawn".into(),
                            args: vec![Arg {
                                mode: ArgMode::Sink,
                                expr: var("x", 3, 16),
                                span: sp(3, 11),
                            }],
                            span: sp(3, 5),
                        },
                        span: sp(3, 5),
                    },
                    Stmt::Return {
                        value: Some(var("x", 4, 12)),
                        span: sp(4, 5),
                    },
                ]),
                span: sp(1, 1),
            },
            // 2. Non-Copy owned value (`str`) transferred to `chan_send` followed by reuse -> E1002
            FnDef {
                name: "bad_chan_send_non_copy".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Str,
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: Some(vec![
                    Stmt::Let {
                        name: "msg".into(),
                        mutable: false,
                        ty: Some(Type::Str),
                        value: lit_str("hello", 8),
                        span: sp(8, 5),
                    },
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "chan_send".into(),
                            args: vec![Arg {
                                mode: ArgMode::Let,
                                expr: var("msg", 9, 15),
                                span: sp(9, 15),
                            }],
                            span: sp(9, 5),
                        },
                        span: sp(9, 5),
                    },
                    Stmt::Return {
                        value: Some(var("msg", 10, 12)),
                        span: sp(10, 5),
                    },
                ]),
                span: sp(7, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        2,
        "expected 2 E1002 errors across spawn and chan_send, got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E1002UseAfterMove),
        "expected all errors to be E1002UseAfterMove, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn adr12_missing_spawn_capability_for_using_spawn_callee_and_parallel_stmt() {
    let module = Module {
        name: "adr12_missing_spawn_stmt".into(),
        structs: vec![],
        functions: vec![
            FnDef {
                name: "helper_spawn".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![Capability::Spawn],
                where_clauses: vec![],
                body: Some(vec![]),
                span: sp(1, 1),
            },
            FnDef {
                name: "main".into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(vec![
                    // 1. Calling a `using(Spawn)` function without `using(Spawn)` -> E5002
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "helper_spawn".into(),
                            args: vec![],
                            span: sp(4, 5),
                        },
                        span: sp(4, 5),
                    },
                    // 2. Calling `scoped_spawn` without `using(Spawn)` -> E5002
                    Stmt::Expr {
                        expr: Expr::Call {
                            callee: "scoped_spawn".into(),
                            args: vec![Arg {
                                mode: ArgMode::Let,
                                expr: lit_i32(1, 5),
                                span: sp(5, 18),
                            }],
                            span: sp(5, 5),
                        },
                        span: sp(5, 5),
                    },
                    // 3. `Stmt::Parallel` without `using(Spawn)` -> E5002
                    Stmt::Parallel {
                        branches: vec![
                            vec![Stmt::Let {
                                name: "a".into(),
                                mutable: false,
                                ty: Some(Type::I32),
                                value: lit_i32(1, 7),
                                span: sp(7, 9),
                            }],
                            vec![Stmt::Let {
                                name: "b".into(),
                                mutable: false,
                                ty: Some(Type::I32),
                                value: lit_i32(2, 8),
                                span: sp(8, 9),
                            }],
                        ],
                        span: sp(6, 5),
                    },
                ]),
                span: sp(3, 1),
            },
        ],
    };

    let report = check_module(&module);
    assert!(!report.is_ok());
    assert_eq!(
        report.error_count(),
        3,
        "expected 3 E5002 errors, got: {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| d.code == DiagnosticCode::E5002MissingSpawnCapability),
        "expected all errors to be E5002MissingSpawnCapability, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn adr12_parallel_stmt_data_race_rejected_and_concurrent_reads_allowed() {
    // 1. Two branches mutating the same outer variable -> E1003AliasingViolation
    let write_race = Module {
        name: "adr12_parallel_write_race".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "race".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "x".into(),
                    mutable: true,
                    ty: Some(Type::I32),
                    value: lit_i32(0, 2),
                    span: sp(2, 5),
                },
                Stmt::Parallel {
                    branches: vec![
                        vec![Stmt::Assign {
                            place: Place::var("x", sp(4, 9)),
                            value: lit_i32(1, 4),
                            span: sp(4, 9),
                        }],
                        vec![Stmt::Assign {
                            place: Place::var("x", sp(5, 9)),
                            value: lit_i32(2, 5),
                            span: sp(5, 9),
                        }],
                    ],
                    span: sp(3, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };
    let race_report = check_module(&write_race);
    assert!(!race_report.is_ok());
    assert_eq!(race_report.error_count(), 1);
    assert!(race_report.has_error(DiagnosticCode::E1003AliasingViolation));
    assert!(!race_report.diagnostics[0].related.is_empty());

    // 2. One branch mutating `x` and another branch reading `x` -> E1003AliasingViolation
    let rw_race = Module {
        name: "adr12_parallel_rw_race".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "rw_race".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "x".into(),
                    mutable: true,
                    ty: Some(Type::I32),
                    value: lit_i32(10, 2),
                    span: sp(2, 5),
                },
                Stmt::Parallel {
                    branches: vec![
                        vec![Stmt::Assign {
                            place: Place::var("x", sp(4, 9)),
                            value: lit_i32(20, 4),
                            span: sp(4, 9),
                        }],
                        vec![Stmt::Let {
                            name: "y".into(),
                            mutable: false,
                            ty: Some(Type::I32),
                            value: var("x", 5, 17),
                            span: sp(5, 9),
                        }],
                    ],
                    span: sp(3, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };
    let rw_report = check_module(&rw_race);
    assert!(!rw_report.is_ok());
    assert!(rw_report.has_error(DiagnosticCode::E1003AliasingViolation));

    // 3. Two branches concurrently reading (`let`) the same outer variable AND mutating
    //    disjoint outer variables -> accepted (0 errors).
    let safe_parallel = Module {
        name: "adr12_parallel_safe".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "safe_par".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![
                Stmt::Let {
                    name: "shared".into(),
                    mutable: false,
                    ty: Some(Type::I32),
                    value: lit_i32(100, 2),
                    span: sp(2, 5),
                },
                Stmt::Let {
                    name: "out_a".into(),
                    mutable: true,
                    ty: Some(Type::I32),
                    value: lit_i32(0, 3),
                    span: sp(3, 5),
                },
                Stmt::Let {
                    name: "out_b".into(),
                    mutable: true,
                    ty: Some(Type::I32),
                    value: lit_i32(0, 4),
                    span: sp(4, 5),
                },
                Stmt::Parallel {
                    branches: vec![
                        vec![Stmt::Assign {
                            place: Place::var("out_a", sp(6, 9)),
                            value: Expr::Binary {
                                op: BinOp::Add,
                                lhs: Box::new(var("shared", 6, 17)),
                                rhs: Box::new(lit_i32(1, 6)),
                                span: sp(6, 17),
                            },
                            span: sp(6, 9),
                        }],
                        vec![Stmt::Assign {
                            place: Place::var("out_b", sp(7, 9)),
                            value: Expr::Binary {
                                op: BinOp::Add,
                                lhs: Box::new(var("shared", 7, 17)),
                                rhs: Box::new(lit_i32(2, 7)),
                                span: sp(7, 17),
                            },
                            span: sp(7, 9),
                        }],
                    ],
                    span: sp(5, 5),
                },
            ]),
            span: sp(1, 1),
        }],
    };
    let safe_report = check_module(&safe_parallel);
    assert!(
        safe_report.is_ok(),
        "expected concurrent reads + disjoint writes in Stmt::Parallel to pass, got: {:?}",
        safe_report.diagnostics
    );
}

#[test]
fn static_requires_early_exit_guard_narrowing_positive() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let lit64 = |v: i64, line: usize| Expr::Lit {
        lit: Literal::I64(v),
        span: sp(line, 5),
    };
    let bin = |op: BinOp, lhs: Expr, rhs: Expr, line: usize| Expr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span: sp(line, 5),
    };
    let fail_i64_i32 = |code: i32, line: usize| Stmt::Return {
        value: Some(Expr::ErrVal {
            ok_ty: Type::I64,
            expr: Box::new(lit_i32(code, line)),
            span: sp(line, 9),
        }),
        span: sp(line, 9),
    };
    let ok_i64_i32 = |val: Expr, line: usize| Stmt::Return {
        value: Some(Expr::OkVal {
            expr: Box::new(val),
            err_ty: Type::I32,
            span: sp(line, 5),
        }),
        span: sp(line, 5),
    };

    // require_pos(ver: i64) where static requires ver > 0
    let require_pos = FnDef {
        name: "require_pos".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(1, 16),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Gt,
                lhs: ContractTerm::Var("ver".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(2, 11),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(var("ver", 3, 12)),
            span: sp(3, 5),
        }]),
        span: sp(1, 1),
    };

    // require_pos_pair(ver: i64, plen: i64) where static requires ver > 0 && plen > 0
    let require_pos_pair = FnDef {
        name: "require_pos_pair".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "ver".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(5, 21),
            },
            Param {
                name: "plen".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(5, 31),
            },
        ],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Gt,
                    lhs: ContractTerm::Var("ver".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(6, 11),
            },
            WhereClause {
                predicate: Predicate::Cmp {
                    op: CmpOp::Gt,
                    lhs: ContractTerm::Var("plen".into()),
                    rhs: ContractTerm::Int(0),
                },
                span: sp(7, 11),
            },
        ],
        body: Some(vec![Stmt::Return {
            value: Some(bin(BinOp::Add, var("ver", 8, 12), var("plen", 8, 18), 8)),
            span: sp(8, 5),
        }]),
        span: sp(5, 1),
    };

    // require_pos_usize(n: usize) where static requires n > 0
    let require_pos_usize = FnDef {
        name: "require_pos_usize".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "n".into(),
            mode: ParamMode::Let,
            ty: Type::Usize,
            span: sp(10, 22),
        }],
        ret_ty: Type::Usize,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Gt,
                lhs: ContractTerm::Var("n".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(11, 11),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(var("n", 12, 12)),
            span: sp(12, 5),
        }]),
        span: sp(10, 1),
    };

    // Positive 1: `if ver <= 0 { fail 102; }` followed by `require_pos(ver)`
    let pos1_fail_guard = FnDef {
        name: "pos1_fail_guard".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(15, 20),
        }],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(BinOp::Le, var("ver", 16, 8), lit64(0, 16), 16),
                then_branch: vec![fail_i64_i32(102, 17)],
                else_branch: vec![],
                span: sp(16, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 19, 17),
                        span: sp(19, 17),
                    }],
                    span: sp(19, 5),
                },
                19,
            ),
        ]),
        span: sp(15, 1),
    };

    // Positive 2: `if ver <= 0 { return -1; }` followed by `require_pos(ver)`
    let pos2_return_guard = FnDef {
        name: "pos2_return_guard".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(22, 22),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(BinOp::Le, var("ver", 23, 8), lit64(0, 23), 23),
                then_branch: vec![Stmt::Return {
                    value: Some(lit64(-1, 24)),
                    span: sp(24, 9),
                }],
                else_branch: vec![],
                span: sp(23, 5),
            },
            Stmt::Return {
                value: Some(Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 26, 24),
                        span: sp(26, 24),
                    }],
                    span: sp(26, 12),
                }),
                span: sp(26, 5),
            },
        ]),
        span: sp(22, 1),
    };

    // Positive 3: `if ver <= 0 || plen <= 0 { fail 102; }` (De Morgan's law on `||`)
    let pos3_or_guard = FnDef {
        name: "pos3_or_guard".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "ver".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(29, 18),
            },
            Param {
                name: "plen".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(29, 28),
            },
        ],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(
                    BinOp::Or,
                    bin(BinOp::Le, var("ver", 30, 8), lit64(0, 30), 30),
                    bin(BinOp::Le, var("plen", 30, 20), lit64(0, 30), 30),
                    30,
                ),
                then_branch: vec![fail_i64_i32(102, 31)],
                else_branch: vec![],
                span: sp(30, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos_pair".into(),
                    args: vec![
                        Arg {
                            mode: ArgMode::Let,
                            expr: var("ver", 33, 22),
                            span: sp(33, 22),
                        },
                        Arg {
                            mode: ArgMode::Let,
                            expr: var("plen", 33, 27),
                            span: sp(33, 27),
                        },
                    ],
                    span: sp(33, 5),
                },
                33,
            ),
        ]),
        span: sp(29, 1),
    };

    // Positive 4: `if ver > 0 { let _ok = 1; } else { fail 102; }` (else terminates)
    let pos4_else_fail_guard = FnDef {
        name: "pos4_else_fail_guard".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(36, 25),
        }],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(BinOp::Gt, var("ver", 37, 8), lit64(0, 37), 37),
                then_branch: vec![Stmt::Let {
                    name: "_ok".into(),
                    mutable: false,
                    ty: Some(Type::I64),
                    value: lit64(1, 38),
                    span: sp(38, 9),
                }],
                else_branch: vec![fail_i64_i32(102, 40)],
                span: sp(37, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 42, 17),
                        span: sp(42, 17),
                    }],
                    span: sp(42, 5),
                },
                42,
            ),
        ]),
        span: sp(36, 1),
    };

    // Positive 5: `if !(ver > 0) { fail 102; }` (unary `!`) and `if n == 0 { return 0; }` on `usize`
    let pos5_not_and_ne_guard = FnDef {
        name: "pos5_not_and_ne_guard".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "ver".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(45, 26),
            },
            Param {
                name: "n".into(),
                mode: ParamMode::Let,
                ty: Type::Usize,
                span: sp(45, 36),
            },
        ],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: Expr::Unary {
                    op: UnOp::Not,
                    operand: Box::new(bin(BinOp::Gt, var("ver", 46, 10), lit64(0, 46), 46)),
                    span: sp(46, 8),
                },
                then_branch: vec![fail_i64_i32(102, 47)],
                else_branch: vec![],
                span: sp(46, 5),
            },
            Stmt::If {
                cond: bin(BinOp::Eq, var("n", 49, 8), lit_usize(0, 49), 49),
                then_branch: vec![fail_i64_i32(103, 50)],
                else_branch: vec![],
                span: sp(49, 5),
            },
            Stmt::Let {
                name: "_u".into(),
                mutable: false,
                ty: Some(Type::Usize),
                value: Expr::Call {
                    callee: "require_pos_usize".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("n", 52, 32),
                        span: sp(52, 32),
                    }],
                    span: sp(52, 14),
                },
                span: sp(52, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 53, 17),
                        span: sp(53, 17),
                    }],
                    span: sp(53, 5),
                },
                53,
            ),
        ]),
        span: sp(45, 1),
    };

    let ext = ExtendedModule {
        module: Module {
            name: "early_exit_guard_positive".into(),
            structs: vec![],
            functions: vec![
                require_pos,
                require_pos_pair,
                require_pos_usize,
                pos1_fail_guard,
                pos2_return_guard,
                pos3_or_guard,
                pos4_else_fail_guard,
                pos5_not_and_ne_guard,
            ],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };

    let mut meta = V02ModuleMeta::default();
    meta.static_contract_clauses
        .insert(("require_pos".into(), 0));
    meta.static_contract_clauses
        .insert(("require_pos_pair".into(), 0));
    meta.static_contract_clauses
        .insert(("require_pos_pair".into(), 1));
    meta.static_contract_clauses
        .insert(("require_pos_usize".into(), 0));

    let report = check_extended_module_v02(&ext, &meta);
    assert!(
        report.is_ok(),
        "expected all early-exit guard narrowing cases to prove static requires, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn static_requires_early_exit_guard_narrowing_negative_soundness() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let lit64 = |v: i64, line: usize| Expr::Lit {
        lit: Literal::I64(v),
        span: sp(line, 5),
    };
    let bin = |op: BinOp, lhs: Expr, rhs: Expr, line: usize| Expr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span: sp(line, 5),
    };
    let fail_i64_i32 = |code: i32, line: usize| Stmt::Return {
        value: Some(Expr::ErrVal {
            ok_ty: Type::I64,
            expr: Box::new(lit_i32(code, line)),
            span: sp(line, 9),
        }),
        span: sp(line, 9),
    };
    let ok_i64_i32 = |val: Expr, line: usize| Stmt::Return {
        value: Some(Expr::OkVal {
            expr: Box::new(val),
            err_ty: Type::I32,
            span: sp(line, 5),
        }),
        span: sp(line, 5),
    };

    let make_require_pos = || FnDef {
        name: "require_pos".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(1, 16),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Gt,
                lhs: ContractTerm::Var("ver".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(2, 11),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(var("ver", 3, 12)),
            span: sp(3, 5),
        }]),
        span: sp(1, 1),
    };

    let check_case = |name: &str, caller: FnDef| {
        let ext = ExtendedModule {
            module: Module {
                name: name.into(),
                structs: vec![],
                functions: vec![make_require_pos(), caller],
            },
            enums: vec![],
            interfaces: vec![],
            impls: vec![],
        };
        let mut meta = V02ModuleMeta::default();
        meta.static_contract_clauses
            .insert(("require_pos".into(), 0));
        check_extended_module_v02(&ext, &meta)
    };

    // Negative 1: `if ver <= 0 { let _x = 1; }` (then-branch does NOT terminate!) -> must emit E3007
    let neg1_non_terminating = FnDef {
        name: "neg1_non_terminating".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(10, 25),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(BinOp::Le, var("ver", 11, 8), lit64(0, 11), 11),
                then_branch: vec![Stmt::Let {
                    name: "_x".into(),
                    mutable: false,
                    ty: Some(Type::I64),
                    value: lit64(1, 12),
                    span: sp(12, 9),
                }],
                else_branch: vec![],
                span: sp(11, 5),
            },
            Stmt::Return {
                value: Some(Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 14, 24),
                        span: sp(14, 24),
                    }],
                    span: sp(14, 12),
                }),
                span: sp(14, 5),
            },
        ]),
        span: sp(10, 1),
    };
    let r1 = check_case("early_exit_neg1", neg1_non_terminating);
    assert!(
        r1.has_error(DiagnosticCode::E3007StaticContractUnproven),
        "non-terminating `if ver <= 0 {{ let _x = 1; }}` must still emit E3007, got: {:?}",
        r1.diagnostics
    );

    // Negative 2: `if ver < 0 { fail 102; }` only proves `ver >= 0`, NOT `ver > 0` -> must emit E3007
    let neg2_off_by_one = FnDef {
        name: "neg2_off_by_one".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(20, 20),
        }],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(BinOp::Lt, var("ver", 21, 8), lit64(0, 21), 21),
                then_branch: vec![fail_i64_i32(102, 22)],
                else_branch: vec![],
                span: sp(21, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 24, 17),
                        span: sp(24, 17),
                    }],
                    span: sp(24, 5),
                },
                24,
            ),
        ]),
        span: sp(20, 1),
    };
    let r2 = check_case("early_exit_neg2", neg2_off_by_one);
    assert!(
        r2.has_error(DiagnosticCode::E3007StaticContractUnproven),
        "`if ver < 0 {{ fail 102; }}` only proves ver >= 0, not ver > 0; must emit E3007, got: {:?}",
        r2.diagnostics
    );

    // Negative 3: `if ver == 0 { fail 102; }` on signed `ver: i64` does NOT prove `ver > 0` -> E3007
    let neg3_ne_signed = FnDef {
        name: "neg3_ne_signed".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "ver".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(30, 19),
        }],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(BinOp::Eq, var("ver", 31, 8), lit64(0, 31), 31),
                then_branch: vec![fail_i64_i32(102, 32)],
                else_branch: vec![],
                span: sp(31, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 34, 17),
                        span: sp(34, 17),
                    }],
                    span: sp(34, 5),
                },
                34,
            ),
        ]),
        span: sp(30, 1),
    };
    let r3 = check_case("early_exit_neg3", neg3_ne_signed);
    assert!(
        r3.has_error(DiagnosticCode::E3007StaticContractUnproven),
        "`if ver == 0 {{ fail 102; }}` on signed i64 must still emit E3007, got: {:?}",
        r3.diagnostics
    );

    // Negative 4: `if ver <= 0 && plen <= 0 { fail 102; }` (negating `&&` gives `||`, cannot narrow `ver > 0`) -> E3007
    let neg4_and_guard = FnDef {
        name: "neg4_and_guard".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "ver".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(40, 19),
            },
            Param {
                name: "plen".into(),
                mode: ParamMode::Let,
                ty: Type::I64,
                span: sp(40, 29),
            },
        ],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::I32),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::If {
                cond: bin(
                    BinOp::And,
                    bin(BinOp::Le, var("ver", 41, 8), lit64(0, 41), 41),
                    bin(BinOp::Le, var("plen", 41, 20), lit64(0, 41), 41),
                    41,
                ),
                then_branch: vec![fail_i64_i32(102, 42)],
                else_branch: vec![],
                span: sp(41, 5),
            },
            ok_i64_i32(
                Expr::Call {
                    callee: "require_pos".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("ver", 44, 17),
                        span: sp(44, 17),
                    }],
                    span: sp(44, 5),
                },
                44,
            ),
        ]),
        span: sp(40, 1),
    };
    let r4 = check_case("early_exit_neg4", neg4_and_guard);
    assert!(
        r4.has_error(DiagnosticCode::E3007StaticContractUnproven),
        "`if ver <= 0 && plen <= 0 {{ fail 102; }}` cannot prove `ver > 0`; must emit E3007, got: {:?}",
        r4.diagnostics
    );
}

#[test]
fn move_only_drop_and_raw_ptr_structs_forbid_implicit_shallow_copy_with_e1002() {
    use fermix_check::{ExtendedModule, ImplDef, V02ModuleMeta, check_extended_module_v02};

    let structs = vec![
        StructDef {
            name: "SafeString".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "data".into(),
                    ty: Type::RawPtr {
                        mutable: true,
                        inner: Box::new(Type::I32),
                    },
                    span: sp(2, 5),
                },
                FieldDef {
                    name: "len".into(),
                    ty: Type::Usize,
                    span: sp(3, 5),
                },
            ],
            span: sp(1, 1),
        },
        StructDef {
            name: "VecI64".into(),
            is_resilient: false,
            fields: vec![
                FieldDef {
                    name: "data".into(),
                    ty: Type::RawPtr {
                        mutable: true,
                        inner: Box::new(Type::I64),
                    },
                    span: sp(6, 5),
                },
                FieldDef {
                    name: "len".into(),
                    ty: Type::Usize,
                    span: sp(7, 5),
                },
            ],
            span: sp(5, 1),
        },
        StructDef {
            name: "MutexI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "handle".into(),
                ty: Type::I64,
                span: sp(10, 5),
            }],
            span: sp(9, 1),
        },
        StructDef {
            name: "CustomResource".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "fd".into(),
                ty: Type::I64,
                span: sp(13, 5),
            }],
            span: sp(12, 1),
        },
        StructDef {
            name: "TransitiveDropOwner".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "inner".into(),
                ty: Type::Struct("CustomResource".into()),
                span: sp(16, 5),
            }],
            span: sp(15, 1),
        },
        // Raw-pointer-owning struct WITHOUT an explicit Drop impl is STILL non-Copy (move-only).
        StructDef {
            name: "RawBufOwner".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "ptr".into(),
                ty: Type::RawPtr {
                    mutable: true,
                    inner: Box::new(Type::I64),
                },
                span: sp(19, 5),
            }],
            span: sp(18, 1),
        },
    ];

    let mk_drop = |ty_name: &str, line: usize| ImplDef {
        interface_name: "Drop".into(),
        target_type: ty_name.into(),
        methods: vec![FnDef {
            name: "drop".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Sink,
                ty: Type::Struct(ty_name.into()),
                span: sp(line, 13),
            }],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![]),
            span: sp(line, 5),
        }],
        span: sp(line, 1),
    };

    let impls = vec![
        mk_drop("SafeString", 22),
        mk_drop("VecI64", 24),
        mk_drop("MutexI64", 26),
        mk_drop("CustomResource", 28),
    ];

    let helper_fns = vec![
        FnDef {
            name: "string_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("SafeString".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(30, 1),
        },
        FnDef {
            name: "string_len".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "s".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("SafeString".into()),
                span: sp(31, 15),
            }],
            ret_ty: Type::Usize,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(31, 1),
        },
        FnDef {
            name: "vec_i64_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("VecI64".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(32, 1),
        },
        FnDef {
            name: "vec_i64_len".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "v".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("VecI64".into()),
                span: sp(33, 16),
            }],
            ret_ty: Type::Usize,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(33, 1),
        },
        FnDef {
            name: "mutex_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("MutexI64".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(34, 1),
        },
        FnDef {
            name: "mutex_use".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "m".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("MutexI64".into()),
                span: sp(35, 14),
            }],
            ret_ty: Type::I64,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(35, 1),
        },
        FnDef {
            name: "res_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("CustomResource".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(36, 1),
        },
        FnDef {
            name: "res_use".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "r".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("CustomResource".into()),
                span: sp(37, 12),
            }],
            ret_ty: Type::I64,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(37, 1),
        },
        FnDef {
            name: "outer_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("TransitiveDropOwner".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(38, 1),
        },
        FnDef {
            name: "outer_use".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "o".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("TransitiveDropOwner".into()),
                span: sp(39, 14),
            }],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(39, 1),
        },
        FnDef {
            name: "raw_owner_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("RawBufOwner".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(40, 1),
        },
        FnDef {
            name: "raw_owner_use".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "r".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("RawBufOwner".into()),
                span: sp(41, 18),
            }],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(41, 1),
        },
    ];

    let run_uam_case =
        |case_name: &str, ctor: &str, user: &str, ty_name: &str, via_reassign: bool| {
            let mut body = vec![Stmt::Let {
                name: "s1".into(),
                mutable: false,
                ty: Some(Type::Struct(ty_name.into())),
                value: Expr::Call {
                    callee: ctor.into(),
                    args: vec![],
                    span: sp(50, 14),
                },
                span: sp(50, 5),
            }];
            if via_reassign {
                body.push(Stmt::Let {
                    name: "s2".into(),
                    mutable: true,
                    ty: Some(Type::Struct(ty_name.into())),
                    value: Expr::Call {
                        callee: ctor.into(),
                        args: vec![],
                        span: sp(51, 14),
                    },
                    span: sp(51, 5),
                });
                body.push(Stmt::Assign {
                    place: Place::var("s2", sp(52, 5)),
                    value: var("s1", 52, 10),
                    span: sp(52, 5),
                });
            } else {
                body.push(Stmt::Let {
                    name: "s2".into(),
                    mutable: false,
                    ty: Some(Type::Struct(ty_name.into())),
                    value: var("s1", 51, 14),
                    span: sp(51, 5),
                });
            }
            body.push(Stmt::Expr {
                expr: Expr::Call {
                    callee: user.into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("s1", 53, 14),
                        span: sp(53, 14),
                    }],
                    span: sp(53, 5),
                },
                span: sp(53, 5),
            });

            let mut fns = helper_fns.clone();
            fns.push(FnDef {
                name: case_name.into(),
                abi: FnAbi::Fermix,
                params: vec![],
                ret_ty: Type::Unit,
                using: vec![],
                where_clauses: vec![],
                body: Some(body),
                span: sp(49, 1),
            });
            let ext = ExtendedModule {
                module: Module {
                    name: case_name.into(),
                    structs: structs.clone(),
                    functions: fns,
                },
                enums: vec![],
                interfaces: vec![],
                impls: impls.clone(),
            };
            check_extended_module_v02(&ext, &V02ModuleMeta::default())
        };

    for (name, ctor, user, ty_name, reassign) in [
        (
            "uam_safe_string",
            "string_new",
            "string_len",
            "SafeString",
            false,
        ),
        ("uam_vec_i64", "vec_i64_new", "vec_i64_len", "VecI64", false),
        ("uam_mutex_i64", "mutex_new", "mutex_use", "MutexI64", false),
        (
            "uam_custom_drop",
            "res_new",
            "res_use",
            "CustomResource",
            false,
        ),
        (
            "uam_custom_drop_reassign",
            "res_new",
            "res_use",
            "CustomResource",
            true,
        ),
        (
            "uam_transitive_drop",
            "outer_new",
            "outer_use",
            "TransitiveDropOwner",
            false,
        ),
        (
            "uam_raw_ptr_struct",
            "raw_owner_new",
            "raw_owner_use",
            "RawBufOwner",
            false,
        ),
    ] {
        let rep = run_uam_case(name, ctor, user, ty_name, reassign);
        assert!(
            rep.has_error(DiagnosticCode::E1002UseAfterMove),
            "case `{name}` must emit E1002UseAfterMove after shallow copy/move of `{ty_name}`, got: {:?}",
            rep.diagnostics
        );
    }

    // Positive test: valid move transfers Drop responsibility from s1 to s2,
    // and `let` borrows do NOT move s2.
    let mut fns = helper_fns;
    fns.push(FnDef {
        name: "valid_move_and_borrow".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Usize,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "s1".into(),
                mutable: false,
                ty: Some(Type::Struct("SafeString".into())),
                value: Expr::Call {
                    callee: "string_new".into(),
                    args: vec![],
                    span: sp(60, 14),
                },
                span: sp(60, 5),
            },
            Stmt::Let {
                name: "s2".into(),
                mutable: false,
                ty: Some(Type::Struct("SafeString".into())),
                value: var("s1", 61, 14),
                span: sp(61, 5),
            },
            Stmt::Let {
                name: "n1".into(),
                mutable: false,
                ty: Some(Type::Usize),
                value: Expr::Call {
                    callee: "string_len".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("s2", 62, 25),
                        span: sp(62, 25),
                    }],
                    span: sp(62, 14),
                },
                span: sp(62, 5),
            },
            Stmt::Return {
                value: Some(Expr::Call {
                    callee: "string_len".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("s2", 63, 23),
                        span: sp(63, 23),
                    }],
                    span: sp(63, 12),
                }),
                span: sp(63, 5),
            },
        ]),
        span: sp(59, 1),
    });
    let ok_ext = ExtendedModule {
        module: Module {
            name: "valid_move_and_borrow".into(),
            structs,
            functions: fns,
        },
        enums: vec![],
        interfaces: vec![],
        impls,
    };
    let ok_rep = check_extended_module_v02(&ok_ext, &V02ModuleMeta::default());
    assert!(
        ok_rep.is_ok(),
        "valid move followed by repeated `let` borrows must pass, got: {:?}",
        ok_rep.diagnostics
    );
    assert_eq!(
        ok_rep.drop_schedule.get("valid_move_and_borrow"),
        Some(&vec![("s2".to_string(), "SafeString".to_string())]),
        "only `s2` (not moved `s1`) should be scheduled for Drop"
    );
}

#[test]
fn typed_spawn_fn_ptr_accepts_matching_worker_and_rejects_mismatched_worker() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let structs = vec![
        StructDef {
            name: "AtomicI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "handle".into(),
                ty: Type::I64,
                span: sp(2, 5),
            }],
            span: sp(1, 1),
        },
        StructDef {
            name: "MutexI64".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "handle".into(),
                ty: Type::I64,
                span: sp(5, 5),
            }],
            span: sp(4, 1),
        },
        StructDef {
            name: "JoinHandle".into(),
            is_resilient: false,
            fields: vec![FieldDef {
                name: "tid".into(),
                ty: Type::I64,
                span: sp(8, 5),
            }],
            span: sp(7, 1),
        },
    ];

    let spawn_atomic_decl = FnDef {
        name: "spawn_atomic".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "worker".into(),
                mode: ParamMode::Let,
                ty: Type::FnPtr {
                    params: vec![(ParamMode::Let, Type::Struct("AtomicI64".into()))],
                    ret_ty: Box::new(Type::Unit),
                },
                span: sp(10, 17),
            },
            Param {
                name: "a".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("AtomicI64".into()),
                span: sp(10, 54),
            },
        ],
        ret_ty: Type::Struct("JoinHandle".into()),
        using: vec![Capability::Spawn],
        where_clauses: vec![],
        body: None,
        span: sp(10, 1),
    };

    let atomic_worker = FnDef {
        name: "atomic_worker".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "a".into(),
            mode: ParamMode::Let,
            ty: Type::Struct("AtomicI64".into()),
            span: sp(12, 18),
        }],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![]),
        span: sp(12, 1),
    };

    let mutex_worker = FnDef {
        name: "mutex_worker".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "m".into(),
            mode: ParamMode::Let,
            ty: Type::Struct("MutexI64".into()),
            span: sp(14, 17),
        }],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![]),
        span: sp(14, 1),
    };

    let bad_mode_worker = FnDef {
        name: "bad_mode_worker".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "a".into(),
            mode: ParamMode::Inout,
            ty: Type::Struct("AtomicI64".into()),
            span: sp(16, 20),
        }],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![]),
        span: sp(16, 1),
    };

    let bad_ret_worker = FnDef {
        name: "bad_ret_worker".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "a".into(),
            mode: ParamMode::Let,
            ty: Type::Struct("AtomicI64".into()),
            span: sp(18, 19),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Lit {
                lit: Literal::I64(0),
                span: sp(19, 5),
            }),
            span: sp(19, 5),
        }]),
        span: sp(18, 1),
    };

    let run_spawn_case = |worker_name: &str| {
        let caller = FnDef {
            name: "caller".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "counter".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("AtomicI64".into()),
                span: sp(25, 11),
            }],
            ret_ty: Type::Unit,
            using: vec![Capability::Spawn],
            where_clauses: vec![],
            body: Some(vec![Stmt::Let {
                name: "h".into(),
                mutable: false,
                ty: Some(Type::Struct("JoinHandle".into())),
                value: Expr::Call {
                    callee: "spawn_atomic".into(),
                    args: vec![
                        Arg {
                            mode: ArgMode::Let,
                            expr: var(worker_name, 26, 26),
                            span: sp(26, 26),
                        },
                        Arg {
                            mode: ArgMode::Let,
                            expr: var("counter", 26, 42),
                            span: sp(26, 42),
                        },
                    ],
                    span: sp(26, 13),
                },
                span: sp(26, 5),
            }]),
            span: sp(25, 1),
        };
        let ext = ExtendedModule {
            module: Module {
                name: "typed_spawn_test".into(),
                structs: structs.clone(),
                functions: vec![
                    spawn_atomic_decl.clone(),
                    atomic_worker.clone(),
                    mutex_worker.clone(),
                    bad_mode_worker.clone(),
                    bad_ret_worker.clone(),
                    caller,
                ],
            },
            enums: vec![],
            interfaces: vec![],
            impls: vec![],
        };
        check_extended_module_v02(&ext, &V02ModuleMeta::default())
    };

    let ok_rep = run_spawn_case("atomic_worker");
    assert!(
        ok_rep.is_ok(),
        "matching `atomic_worker` passed to `spawn_atomic` must succeed, got: {:?}",
        ok_rep.diagnostics
    );

    for bad_worker in ["mutex_worker", "bad_mode_worker", "bad_ret_worker"] {
        let bad_rep = run_spawn_case(bad_worker);
        assert!(
            bad_rep.has_error(DiagnosticCode::E1006TypeMismatch),
            "passing mismatched `{bad_worker}` to `spawn_atomic` must emit E1006TypeMismatch, got: {:?}",
            bad_rep.diagnostics
        );
    }
}

#[test]
fn trusted_std_encapsulates_ffi_while_user_code_still_requires_using_ffi() {
    use fermix_check::{ExtendedModule, ImplDef, V02ModuleMeta, check_extended_module_v02};

    let extern_new = FnDef {
        name: "fmx_atomic_new".into(),
        abi: FnAbi::ExternC,
        params: vec![Param {
            name: "init".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(1, 30),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: None,
        span: sp(1, 1),
    };
    let extern_free = FnDef {
        name: "fmx_atomic_free".into(),
        abi: FnAbi::ExternC,
        params: vec![Param {
            name: "h".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(2, 31),
        }],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: None,
        span: sp(2, 1),
    };
    let atomic_struct = StructDef {
        name: "AtomicI64".into(),
        is_resilient: false,
        fields: vec![FieldDef {
            name: "handle".into(),
            ty: Type::I64,
            span: sp(4, 5),
        }],
        span: sp(3, 1),
    };
    let atomic_drop = ImplDef {
        interface_name: "Drop".into(),
        target_type: "AtomicI64".into(),
        methods: vec![FnDef {
            name: "drop".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Sink,
                ty: Type::Struct("AtomicI64".into()),
                span: sp(7, 13),
            }],
            ret_ty: Type::Unit,
            using: vec![], // NO using(FFI) exposed on stdlib Drop!
            where_clauses: vec![],
            body: Some(vec![Stmt::RawBlock {
                caps: vec!["FFI".into()],
                body: vec![Stmt::Expr {
                    expr: Expr::Call {
                        callee: "fmx_atomic_free".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: Expr::Place(Place::field("self", "handle", sp(9, 29))),
                            span: sp(9, 29),
                        }],
                        span: sp(9, 13),
                    },
                    span: sp(9, 13),
                }],
                span: sp(8, 9),
            }]),
            span: sp(7, 5),
        }],
        span: sp(6, 1),
    };
    let std_atomic_new = FnDef {
        name: "atomic_new".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "init".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(12, 19),
        }],
        ret_ty: Type::Struct("AtomicI64".into()),
        using: vec![], // NO using(FFI) exposed on safe stdlib API!
        where_clauses: vec![],
        body: Some(vec![
            Stmt::RawBlock {
                caps: vec!["FFI".into()],
                body: vec![Stmt::Let {
                    name: "h".into(),
                    mutable: false,
                    ty: Some(Type::I64),
                    value: Expr::Call {
                        callee: "fmx_atomic_new".into(),
                        args: vec![Arg {
                            mode: ArgMode::Let,
                            expr: var("init", 14, 34),
                            span: sp(14, 34),
                        }],
                        span: sp(14, 19),
                    },
                    span: sp(14, 9),
                }],
                span: sp(13, 5),
            },
            Stmt::Return {
                value: Some(Expr::StructInit {
                    struct_name: "AtomicI64".into(),
                    fields: vec![(
                        "handle".into(),
                        Expr::Lit {
                            lit: Literal::I64(1),
                            span: sp(16, 5),
                        },
                    )],
                    span: sp(16, 12),
                }),
                span: sp(16, 5),
            },
        ]),
        span: sp(12, 1),
    };

    // (a) Inside `module std.sync;`, encapsulating `raw(FFI)` and `extern "C"` without `using(FFI)` passes.
    let std_ext = ExtendedModule {
        module: Module {
            name: "std.sync".into(),
            structs: vec![atomic_struct.clone()],
            functions: vec![
                extern_new.clone(),
                extern_free.clone(),
                std_atomic_new.clone(),
            ],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![atomic_drop.clone()],
    };
    let std_rep = check_extended_module_v02(&std_ext, &V02ModuleMeta::default());
    assert!(
        std_rep.is_ok(),
        "`std.sync` functions and Drop impls must encapsulate raw(FFI) without using(FFI), got: {:?}",
        std_rep.diagnostics
    );

    // (b) User code calling safe stdlib API (`atomic_new`) needs NO `using(FFI)` when `std_atomic_new`
    // is marked trusted in `V02ModuleMeta` (merged module scenario).
    let safe_user_caller = FnDef {
        name: "user_worker".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Struct("AtomicI64".into()),
        using: vec![], // NO using(FFI)!
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Call {
                callee: "atomic_new".into(),
                args: vec![Arg {
                    mode: ArgMode::Let,
                    expr: Expr::Lit {
                        lit: Literal::I64(0),
                        span: sp(21, 5),
                    },
                    span: sp(21, 23),
                }],
                span: sp(21, 12),
            }),
            span: sp(21, 5),
        }]),
        span: sp(20, 1),
    };
    let mut meta = V02ModuleMeta::default();
    meta.trusted_std_fns.insert("atomic_new".into());
    meta.trusted_std_types.insert("AtomicI64".into());
    let merged_ext = ExtendedModule {
        module: Module {
            name: "user_app".into(),
            structs: vec![atomic_struct.clone()],
            functions: vec![
                extern_new.clone(),
                extern_free.clone(),
                std_atomic_new,
                safe_user_caller,
            ],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![atomic_drop],
    };
    let merged_rep = check_extended_module_v02(&merged_ext, &meta);
    assert!(
        merged_rep.is_ok(),
        "user code calling safe stdlib API must pass without using(FFI), got: {:?}",
        merged_rep.diagnostics
    );

    // (c) User code outside `std.*` writing `raw(FFI)` without `using(FFI)` is STILL rejected (E2007).
    let bad_user_raw = FnDef {
        name: "bad_raw_ffi".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Unit,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::RawBlock {
            caps: vec!["FFI".into()],
            body: vec![],
            span: sp(31, 5),
        }]),
        span: sp(30, 1),
    };
    let bad_raw_ext = ExtendedModule {
        module: Module {
            name: "user_app".into(),
            structs: vec![],
            functions: vec![bad_user_raw],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let bad_raw_rep = check_extended_module_v02(&bad_raw_ext, &V02ModuleMeta::default());
    assert!(
        bad_raw_rep.has_error(DiagnosticCode::E2007MissingRawCapability),
        "user code with `raw(FFI)` without `using(FFI)` must emit E2007, got: {:?}",
        bad_raw_rep.diagnostics
    );

    // (d) User code outside `std.*` calling `extern "C"` directly without `using(FFI)` is STILL rejected (E2004).
    let bad_user_extern = FnDef {
        name: "bad_extern_call".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Call {
                callee: "fmx_atomic_new".into(),
                args: vec![Arg {
                    mode: ArgMode::Let,
                    expr: Expr::Lit {
                        lit: Literal::I64(0),
                        span: sp(36, 5),
                    },
                    span: sp(36, 27),
                }],
                span: sp(36, 12),
            }),
            span: sp(36, 5),
        }]),
        span: sp(35, 1),
    };
    let bad_ext_call = ExtendedModule {
        module: Module {
            name: "user_app".into(),
            structs: vec![],
            functions: vec![extern_new, bad_user_extern],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let bad_ext_rep = check_extended_module_v02(&bad_ext_call, &V02ModuleMeta::default());
    assert!(
        bad_ext_rep.has_error(DiagnosticCode::E2004MissingFfiCapability),
        "user code calling `extern \"C\"` directly without `using(FFI)` must emit E2004, got: {:?}",
        bad_ext_rep.diagnostics
    );
}

#[test]
fn catch_diverging_fallback_blocks_and_non_diverging_e1006() {
    use fermix_check::{
        EnumDef, EnumVariantDef, ExtendedModule, V02ModuleMeta, check_extended_module_v02,
    };

    let my_err = EnumDef {
        name: "MyErr".into(),
        variants: vec![EnumVariantDef {
            name: "Bad".into(),
            payload: vec![Type::I64],
            span: sp(2, 5),
        }],
        span: sp(1, 1),
    };

    let fallible_fn = FnDef {
        name: "fallible_i64".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::Enum("MyErr".into())),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::OkVal {
                expr: Box::new(Expr::Lit {
                    lit: Literal::I64(42),
                    span: sp(4, 15),
                }),
                err_ty: Type::Enum("MyErr".into()),
                span: sp(4, 12),
            }),
            span: sp(4, 5),
        }]),
        span: sp(3, 1),
    };

    let call_fallible = Expr::Call {
        callee: "fallible_i64".into(),
        args: vec![],
        span: sp(10, 20),
    };

    // 1. `let v: i64 = f() catch e => { return -1; };` passes
    let fn_return_catch = FnDef {
        name: "test_return_catch".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "v".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Catch {
                    expr: Box::new(call_fallible.clone()),
                    err_binding: "e".into(),
                    fallback: Box::new(Expr::Block {
                        stmts: vec![Stmt::Return {
                            value: Some(Expr::Lit {
                                lit: Literal::I64(-1),
                                span: sp(10, 48),
                            }),
                            span: sp(10, 41),
                        }],
                        tail: None,
                        span: sp(10, 39),
                    }),
                    span: sp(10, 20),
                },
                span: sp(10, 5),
            },
            Stmt::Return {
                value: Some(Expr::Place(Place::var("v", sp(11, 12)))),
                span: sp(11, 5),
            },
        ]),
        span: sp(9, 1),
    };

    // 2. `let v: i64 = f() catch e => { fail MyErr.Bad(1); };` passes in fallible function
    let fn_fail_catch = FnDef {
        name: "test_fail_catch".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::I64),
            err: Box::new(Type::Enum("MyErr".into())),
        },
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "v".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Catch {
                    expr: Box::new(call_fallible.clone()),
                    err_binding: "e".into(),
                    fallback: Box::new(Expr::Block {
                        stmts: vec![Stmt::Expr {
                            expr: Expr::Fail {
                                expr: Box::new(Expr::EnumConstruct {
                                    enum_name: "MyErr".into(),
                                    variant: "Bad".into(),
                                    payload: vec![Expr::Lit {
                                        lit: Literal::I64(1),
                                        span: sp(20, 55),
                                    }],
                                    span: sp(20, 45),
                                }),
                                span: sp(20, 40),
                            },
                            span: sp(20, 40),
                        }],
                        tail: None,
                        span: sp(20, 38),
                    }),
                    span: sp(20, 20),
                },
                span: sp(20, 5),
            },
            Stmt::Return {
                value: Some(Expr::OkVal {
                    expr: Box::new(Expr::Place(Place::var("v", sp(21, 15)))),
                    err_ty: Type::Enum("MyErr".into()),
                    span: sp(21, 12),
                }),
                span: sp(21, 5),
            },
        ]),
        span: sp(19, 1),
    };

    // 3. `while cond { let v: i64 = f() catch e => { break; }; }` passes
    let fn_break_catch = FnDef {
        name: "test_break_catch".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "cond".into(),
            mode: ParamMode::Let,
            ty: Type::Bool,
            span: sp(29, 22),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::While {
                cond: Expr::Place(Place::var("cond", sp(30, 11))),
                body: vec![Stmt::Let {
                    name: "v".into(),
                    mutable: false,
                    ty: Some(Type::I64),
                    value: Expr::Catch {
                        expr: Box::new(call_fallible.clone()),
                        err_binding: "e".into(),
                        fallback: Box::new(Expr::Block {
                            stmts: vec![Stmt::Break { span: sp(31, 45) }],
                            tail: None,
                            span: sp(31, 43),
                        }),
                        span: sp(31, 24),
                    },
                    span: sp(31, 9),
                }],
                span: sp(30, 5),
            },
            Stmt::Return {
                value: Some(Expr::Lit {
                    lit: Literal::I64(0),
                    span: sp(33, 12),
                }),
                span: sp(33, 5),
            },
        ]),
        span: sp(29, 1),
    };

    // 4. Diverging `if`/`else` inside `catch` block passes
    let fn_if_catch = FnDef {
        name: "test_if_catch".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "cond".into(),
            mode: ParamMode::Let,
            ty: Type::Bool,
            span: sp(40, 19),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "v".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Catch {
                    expr: Box::new(call_fallible.clone()),
                    err_binding: "e".into(),
                    fallback: Box::new(Expr::Block {
                        stmts: vec![Stmt::If {
                            cond: Expr::Place(Place::var("cond", sp(41, 42))),
                            then_branch: vec![Stmt::Return {
                                value: Some(Expr::Lit {
                                    lit: Literal::I64(-1),
                                    span: sp(41, 56),
                                }),
                                span: sp(41, 49),
                            }],
                            else_branch: vec![Stmt::Return {
                                value: Some(Expr::Lit {
                                    lit: Literal::I64(-2),
                                    span: sp(41, 74),
                                }),
                                span: sp(41, 67),
                            }],
                            span: sp(41, 39),
                        }],
                        tail: None,
                        span: sp(41, 37),
                    }),
                    span: sp(41, 20),
                },
                span: sp(41, 5),
            },
            Stmt::Return {
                value: Some(Expr::Place(Place::var("v", sp(42, 12)))),
                span: sp(42, 5),
            },
        ]),
        span: sp(40, 1),
    };

    let pass_ext = ExtendedModule {
        module: Module {
            name: "catch_diverge_pass".into(),
            structs: vec![],
            functions: vec![
                fallible_fn.clone(),
                fn_return_catch,
                fn_fail_catch,
                fn_break_catch,
                fn_if_catch,
            ],
        },
        enums: vec![my_err.clone()],
        interfaces: vec![],
        impls: vec![],
    };
    let pass_rep = check_extended_module_v02(&pass_ext, &V02ModuleMeta::default());
    assert!(
        pass_rep.is_ok(),
        "diverging catch blocks should pass cleanly, got: {:?}",
        pass_rep.diagnostics
    );

    // 5. Non-diverging `catch e => { let x: i64 = 1; }` still fails E1006 when T is i64!
    let fn_non_diverging_catch = FnDef {
        name: "test_non_diverging_catch".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "v".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Catch {
                    expr: Box::new(call_fallible),
                    err_binding: "e".into(),
                    fallback: Box::new(Expr::Block {
                        stmts: vec![Stmt::Let {
                            name: "x".into(),
                            mutable: false,
                            ty: Some(Type::I64),
                            value: Expr::Lit {
                                lit: Literal::I64(1),
                                span: sp(51, 51),
                            },
                            span: sp(51, 40),
                        }],
                        tail: None,
                        span: sp(51, 38),
                    }),
                    span: sp(51, 20),
                },
                span: sp(51, 5),
            },
            Stmt::Return {
                value: Some(Expr::Place(Place::var("v", sp(52, 12)))),
                span: sp(52, 5),
            },
        ]),
        span: sp(50, 1),
    };

    let fail_ext = ExtendedModule {
        module: Module {
            name: "catch_non_diverge_fail".into(),
            structs: vec![],
            functions: vec![fallible_fn, fn_non_diverging_catch],
        },
        enums: vec![my_err],
        interfaces: vec![],
        impls: vec![],
    };
    let fail_rep = check_extended_module_v02(&fail_ext, &V02ModuleMeta::default());
    assert!(
        fail_rep.has_error(DiagnosticCode::E1006TypeMismatch),
        "non-diverging `catch` block returning () for i64 must emit E1006, got: {:?}",
        fail_rep.diagnostics
    );
}

#[test]
fn primitive_as_casts_and_interval_widening() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let point_struct = StructDef {
        name: "Point".into(),
        fields: vec![FieldDef {
            name: "x".into(),
            ty: Type::I64,
            span: sp(2, 5),
        }],
        is_resilient: false,
        span: sp(1, 1),
    };

    let require_non_neg = FnDef {
        name: "require_non_neg".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "x".into(),
            mode: ParamMode::Let,
            ty: Type::I64,
            span: sp(5, 21),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::Cmp {
                op: CmpOp::Ge,
                lhs: ContractTerm::Var("x".into()),
                rhs: ContractTerm::Int(0),
            },
            span: sp(5, 35),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Place(Place::var("x", sp(6, 12)))),
            span: sp(6, 5),
        }]),
        span: sp(5, 1),
    };

    // Valid casts: u8 as i64 (preserving [0, 255] to satisfy static requires x >= 0),
    // usize as i64, i64 as u32, bool as i64, f64 as i64
    let cast_pass_fn = FnDef {
        name: "test_casts".into(),
        abi: FnAbi::Fermix,
        params: vec![
            Param {
                name: "b".into(),
                mode: ParamMode::Let,
                ty: Type::U8,
                span: sp(10, 15),
            },
            Param {
                name: "u".into(),
                mode: ParamMode::Let,
                ty: Type::Usize,
                span: sp(10, 23),
            },
            Param {
                name: "flag".into(),
                mode: ParamMode::Let,
                ty: Type::Bool,
                span: sp(10, 34),
            },
            Param {
                name: "flt".into(),
                mode: ParamMode::Let,
                ty: Type::F64,
                span: sp(10, 46),
            },
        ],
        ret_ty: Type::U32,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "wide".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Cast {
                    expr: Box::new(Expr::Place(Place::var("b", sp(11, 20)))),
                    ty: Type::I64,
                    span: sp(11, 22),
                },
                span: sp(11, 5),
            },
            Stmt::Let {
                name: "checked".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Call {
                    callee: "require_non_neg".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: Expr::Place(Place::var("wide", sp(12, 35))),
                        span: sp(12, 35),
                    }],
                    span: sp(12, 20),
                },
                span: sp(12, 5),
            },
            Stmt::Let {
                name: "u_as_i64".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Cast {
                    expr: Box::new(Expr::Place(Place::var("u", sp(13, 24)))),
                    ty: Type::I64,
                    span: sp(13, 26),
                },
                span: sp(13, 5),
            },
            Stmt::Let {
                name: "b_as_i64".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Cast {
                    expr: Box::new(Expr::Place(Place::var("flag", sp(14, 24)))),
                    ty: Type::I64,
                    span: sp(14, 29),
                },
                span: sp(14, 5),
            },
            Stmt::Let {
                name: "f_as_i64".into(),
                mutable: false,
                ty: Some(Type::I64),
                value: Expr::Cast {
                    expr: Box::new(Expr::Place(Place::var("flt", sp(15, 24)))),
                    ty: Type::I64,
                    span: sp(15, 28),
                },
                span: sp(15, 5),
            },
            Stmt::Return {
                value: Some(Expr::Cast {
                    expr: Box::new(Expr::Place(Place::var("checked", sp(16, 12)))),
                    ty: Type::U32,
                    span: sp(16, 20),
                }),
                span: sp(16, 5),
            },
        ]),
        span: sp(10, 1),
    };

    let pass_ext = ExtendedModule {
        module: Module {
            name: "cast_pass".into(),
            structs: vec![point_struct.clone()],
            functions: vec![require_non_neg, cast_pass_fn],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let mut static_meta = V02ModuleMeta::default();
    static_meta
        .static_contract_clauses
        .insert(("require_non_neg".into(), 0));
    let pass_rep = check_extended_module_v02(&pass_ext, &static_meta);
    assert!(
        pass_rep.is_ok(),
        "valid primitive `as` casts and u8->i64 static contract proof should pass, got: {:?}",
        pass_rep.diagnostics
    );

    // Invalid cast: struct as i64 must emit E1006
    let bad_cast_fn = FnDef {
        name: "bad_struct_cast".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "p".into(),
            mode: ParamMode::Let,
            ty: Type::Struct("Point".into()),
            span: sp(20, 20),
        }],
        ret_ty: Type::I64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::Cast {
                expr: Box::new(Expr::Place(Place::var("p", sp(21, 12)))),
                ty: Type::I64,
                span: sp(21, 14),
            }),
            span: sp(21, 5),
        }]),
        span: sp(20, 1),
    };

    let fail_ext = ExtendedModule {
        module: Module {
            name: "cast_fail".into(),
            structs: vec![point_struct],
            functions: vec![bad_cast_fn],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let fail_rep = check_extended_module_v02(&fail_ext, &V02ModuleMeta::default());
    assert!(
        fail_rep.has_error(DiagnosticCode::E1006TypeMismatch),
        "casting struct as i64 must emit E1006, got: {:?}",
        fail_rep.diagnostics
    );
}

#[test]
fn field_and_index_assign_move_only_consumes_source_with_e1002() {
    use fermix_check::{ExtendedModule, ImplDef, V02ModuleMeta, check_extended_module_v02};

    let note_struct = StructDef {
        name: "Note".into(),
        is_resilient: false,
        fields: vec![FieldDef {
            name: "id".into(),
            ty: Type::I64,
            span: sp(2, 5),
        }],
        span: sp(1, 1),
    };
    let record_struct = StructDef {
        name: "Record".into(),
        is_resilient: false,
        fields: vec![FieldDef {
            name: "field".into(),
            ty: Type::Struct("Note".into()),
            span: sp(6, 5),
        }],
        span: sp(5, 1),
    };
    let drop_impl = ImplDef {
        interface_name: "Drop".into(),
        target_type: "Note".into(),
        methods: vec![FnDef {
            name: "drop".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "self".into(),
                mode: ParamMode::Sink,
                ty: Type::Struct("Note".into()),
                span: sp(10, 13),
            }],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(vec![]),
            span: sp(10, 5),
        }],
        span: sp(9, 1),
    };
    let helper_fns = vec![
        FnDef {
            name: "note_new".into(),
            abi: FnAbi::Fermix,
            params: vec![],
            ret_ty: Type::Struct("Note".into()),
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(12, 1),
        },
        FnDef {
            name: "note_use".into(),
            abi: FnAbi::Fermix,
            params: vec![Param {
                name: "n".into(),
                mode: ParamMode::Let,
                ty: Type::Struct("Note".into()),
                span: sp(13, 13),
            }],
            ret_ty: Type::I64,
            using: vec![],
            where_clauses: vec![],
            body: None,
            span: sp(13, 1),
        },
    ];

    let run_fn = |fn_name: &str, params: Vec<Param>, body: Vec<Stmt>| {
        let mut fns = helper_fns.clone();
        fns.push(FnDef {
            name: fn_name.into(),
            abi: FnAbi::Fermix,
            params,
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            body: Some(body),
            span: sp(20, 1),
        });
        let ext = ExtendedModule {
            module: Module {
                name: fn_name.into(),
                structs: vec![note_struct.clone(), record_struct.clone()],
                functions: fns,
            },
            enums: vec![],
            interfaces: vec![],
            impls: vec![drop_impl.clone()],
        };
        check_extended_module_v02(&ext, &V02ModuleMeta::default())
    };

    let mk_note_call = |line: usize| Expr::Call {
        callee: "note_new".into(),
        args: vec![],
        span: sp(line, 16),
    };
    let mk_record_init = |line: usize| Expr::StructInit {
        struct_name: "Record".into(),
        fields: vec![("field".into(), mk_note_call(line))],
        span: sp(line, 14),
    };
    let mk_use_note = |name: &str, line: usize| Stmt::Expr {
        expr: Expr::Call {
            callee: "note_use".into(),
            args: vec![Arg {
                mode: ArgMode::Let,
                expr: var(name, line, 14),
                span: sp(line, 14),
            }],
            span: sp(line, 5),
        },
        span: sp(line, 5),
    };

    // 1. `r.field = note;` followed by reusing `note` -> E1002
    let field_uam = run_fn(
        "field_assign_uam",
        vec![],
        vec![
            Stmt::Let {
                name: "r".into(),
                mutable: true,
                ty: Some(Type::Struct("Record".into())),
                value: mk_record_init(21),
                span: sp(21, 5),
            },
            Stmt::Let {
                name: "note".into(),
                mutable: false,
                ty: Some(Type::Struct("Note".into())),
                value: mk_note_call(22),
                span: sp(22, 5),
            },
            Stmt::Assign {
                place: Place::field("r", "field", sp(23, 5)),
                value: var("note", 23, 15),
                span: sp(23, 5),
            },
            mk_use_note("note", 24),
        ],
    );
    assert!(
        field_uam.has_error(DiagnosticCode::E1002UseAfterMove),
        "`r.field = note;` followed by reusing `note` must fail with E1002, got: {:?}",
        field_uam.diagnostics
    );

    // 2. `r.field = note;` without reusing `note` -> passes, and only `r` is dropped
    let field_ok = run_fn(
        "field_assign_ok",
        vec![],
        vec![
            Stmt::Let {
                name: "r".into(),
                mutable: true,
                ty: Some(Type::Struct("Record".into())),
                value: mk_record_init(21),
                span: sp(21, 5),
            },
            Stmt::Let {
                name: "note".into(),
                mutable: false,
                ty: Some(Type::Struct("Note".into())),
                value: mk_note_call(22),
                span: sp(22, 5),
            },
            Stmt::Assign {
                place: Place::field("r", "field", sp(23, 5)),
                value: var("note", 23, 15),
                span: sp(23, 5),
            },
        ],
    );
    assert!(
        field_ok.is_ok(),
        "`r.field = note;` without reuse should pass, got: {:?}",
        field_ok.diagnostics
    );
    assert_eq!(
        field_ok.drop_schedule.get("field_assign_ok"),
        Some(&vec![("r".to_string(), "Record".to_string())]),
        "moved `note` must not be scheduled for Drop alongside `r`"
    );

    // 3. `arr[0] = note;` followed by reusing `note` -> E1002
    let arr_ty = Type::Array {
        elem: Box::new(Type::Struct("Note".into())),
        len: 1,
    };
    let index_uam = run_fn(
        "index_assign_uam",
        vec![],
        vec![
            Stmt::Let {
                name: "arr".into(),
                mutable: true,
                ty: Some(arr_ty.clone()),
                value: Expr::ArrayLit {
                    elems: vec![mk_note_call(21)],
                    span: sp(21, 16),
                },
                span: sp(21, 5),
            },
            Stmt::Let {
                name: "note".into(),
                mutable: false,
                ty: Some(Type::Struct("Note".into())),
                value: mk_note_call(22),
                span: sp(22, 5),
            },
            Stmt::IndexAssign {
                target: var("arr", 23, 5),
                index: Expr::Lit {
                    lit: Literal::I64(0),
                    span: sp(23, 9),
                },
                value: var("note", 23, 14),
                span: sp(23, 5),
            },
            mk_use_note("note", 24),
        ],
    );
    assert!(
        index_uam.has_error(DiagnosticCode::E1002UseAfterMove),
        "`arr[0] = note;` followed by reusing `note` must fail with E1002, got: {:?}",
        index_uam.diagnostics
    );

    // 4. `arr[0] = note;` without reusing `note` -> passes
    let index_ok = run_fn(
        "index_assign_ok",
        vec![],
        vec![
            Stmt::Let {
                name: "arr".into(),
                mutable: true,
                ty: Some(arr_ty),
                value: Expr::ArrayLit {
                    elems: vec![mk_note_call(21)],
                    span: sp(21, 16),
                },
                span: sp(21, 5),
            },
            Stmt::Let {
                name: "note".into(),
                mutable: false,
                ty: Some(Type::Struct("Note".into())),
                value: mk_note_call(22),
                span: sp(22, 5),
            },
            Stmt::IndexAssign {
                target: var("arr", 23, 5),
                index: Expr::Lit {
                    lit: Literal::I64(0),
                    span: sp(23, 9),
                },
                value: var("note", 23, 14),
                span: sp(23, 5),
            },
        ],
    );
    assert!(
        index_ok.is_ok(),
        "`arr[0] = note;` without reuse should pass, got: {:?}",
        index_ok.diagnostics
    );

    // 5. `r.field = if cond { note1 } else { note2 };` moves both branch sources -> E1002 on reuse
    let if_move_uam = run_fn(
        "field_assign_if_move_uam",
        vec![Param {
            name: "cond".into(),
            mode: ParamMode::Let,
            ty: Type::Bool,
            span: sp(20, 30),
        }],
        vec![
            Stmt::Let {
                name: "r".into(),
                mutable: true,
                ty: Some(Type::Struct("Record".into())),
                value: mk_record_init(21),
                span: sp(21, 5),
            },
            Stmt::Let {
                name: "note1".into(),
                mutable: false,
                ty: Some(Type::Struct("Note".into())),
                value: mk_note_call(22),
                span: sp(22, 5),
            },
            Stmt::Let {
                name: "note2".into(),
                mutable: false,
                ty: Some(Type::Struct("Note".into())),
                value: mk_note_call(23),
                span: sp(23, 5),
            },
            Stmt::Assign {
                place: Place::field("r", "field", sp(24, 5)),
                value: Expr::If {
                    cond: Box::new(var("cond", 24, 18)),
                    then_branch: Box::new(var("note1", 24, 25)),
                    else_branch: Some(Box::new(var("note2", 24, 39))),
                    span: sp(24, 15),
                },
                span: sp(24, 5),
            },
            mk_use_note("note1", 25),
        ],
    );
    assert!(
        if_move_uam.has_error(DiagnosticCode::E1002UseAfterMove),
        "reusing `note1` after moving it via `if` into `r.field` must fail with E1002, got: {:?}",
        if_move_uam.diagnostics
    );
}

#[test]
fn if_expr_value_type_checking_interval_join_and_mismatch() {
    use fermix_check::{ExtendedModule, V02ModuleMeta, check_extended_module_v02};

    let require_unit_bit = FnDef {
        name: "require_unit_bit".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "v".into(),
            mode: ParamMode::Let,
            ty: Type::U64,
            span: sp(1, 21),
        }],
        ret_ty: Type::U64,
        using: vec![],
        where_clauses: vec![WhereClause {
            predicate: Predicate::And(
                Box::new(Predicate::Cmp {
                    op: CmpOp::Ge,
                    lhs: ContractTerm::Var("v".into()),
                    rhs: ContractTerm::Int(0),
                }),
                Box::new(Predicate::Cmp {
                    op: CmpOp::Le,
                    lhs: ContractTerm::Var("v".into()),
                    rhs: ContractTerm::Int(1),
                }),
            ),
            span: sp(1, 35),
        }],
        body: Some(vec![Stmt::Return {
            value: Some(var("v", 2, 12)),
            span: sp(2, 5),
        }]),
        span: sp(1, 1),
    };

    let cast_u64 = |n: i64, line: usize, col: usize| Expr::Cast {
        expr: Box::new(Expr::Lit {
            lit: Literal::I64(n),
            span: sp(line, col),
        }),
        ty: Type::U64,
        span: sp(line, col),
    };

    // Valid: `let x: u64 = if cond { 1 as u64 } else { 0 as u64 };` with joined interval [0, 1]
    // and `let y: u64 = if cond { 1 as u64 } else { return 0 as u64; };` (T and Never).
    let pass_fn = FnDef {
        name: "if_u64_pass".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "cond".into(),
            mode: ParamMode::Let,
            ty: Type::Bool,
            span: sp(5, 16),
        }],
        ret_ty: Type::U64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "x".into(),
                mutable: false,
                ty: Some(Type::U64),
                value: Expr::If {
                    cond: Box::new(var("cond", 6, 21)),
                    then_branch: Box::new(Expr::Block {
                        stmts: vec![],
                        tail: Some(Box::new(cast_u64(1, 6, 28))),
                        span: sp(6, 26),
                    }),
                    else_branch: Some(Box::new(Expr::Block {
                        stmts: vec![],
                        tail: Some(Box::new(cast_u64(0, 6, 46))),
                        span: sp(6, 44),
                    })),
                    span: sp(6, 18),
                },
                span: sp(6, 5),
            },
            Stmt::Let {
                name: "checked".into(),
                mutable: false,
                ty: Some(Type::U64),
                value: Expr::Call {
                    callee: "require_unit_bit".into(),
                    args: vec![Arg {
                        mode: ArgMode::Let,
                        expr: var("x", 7, 37),
                        span: sp(7, 37),
                    }],
                    span: sp(7, 20),
                },
                span: sp(7, 5),
            },
            Stmt::Let {
                name: "y".into(),
                mutable: false,
                ty: Some(Type::U64),
                value: Expr::If {
                    cond: Box::new(var("cond", 8, 21)),
                    then_branch: Box::new(cast_u64(1, 8, 28)),
                    else_branch: Some(Box::new(Expr::Block {
                        stmts: vec![Stmt::Return {
                            value: Some(var("checked", 8, 52)),
                            span: sp(8, 45),
                        }],
                        tail: None,
                        span: sp(8, 43),
                    })),
                    span: sp(8, 18),
                },
                span: sp(8, 5),
            },
            Stmt::Return {
                value: Some(var("y", 9, 12)),
                span: sp(9, 5),
            },
        ]),
        span: sp(5, 1),
    };

    let pass_ext = ExtendedModule {
        module: Module {
            name: "if_expr_pass".into(),
            structs: vec![],
            functions: vec![require_unit_bit, pass_fn],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let mut meta = V02ModuleMeta::default();
    meta.static_contract_clauses
        .insert(("require_unit_bit".into(), 0));
    let pass_rep = check_extended_module_v02(&pass_ext, &meta);
    assert!(
        pass_rep.is_ok(),
        "valid `if` value expression with u64 branches and interval [0, 1] should pass, got: {:?}",
        pass_rep.diagnostics
    );
    assert_eq!(
        pass_rep.inferred_local_type("if_u64_pass", "x"),
        Some(&Type::U64)
    );

    // Mismatched branch types: `if cond { 1 as u64 } else { true }` -> E1006
    let mismatch_fn = FnDef {
        name: "if_mismatch".into(),
        abi: FnAbi::Fermix,
        params: vec![Param {
            name: "cond".into(),
            mode: ParamMode::Let,
            ty: Type::Bool,
            span: sp(12, 16),
        }],
        ret_ty: Type::U64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![Stmt::Return {
            value: Some(Expr::If {
                cond: Box::new(var("cond", 13, 15)),
                then_branch: Box::new(cast_u64(1, 13, 22)),
                else_branch: Some(Box::new(Expr::Lit {
                    lit: Literal::Bool(true),
                    span: sp(13, 40),
                })),
                span: sp(13, 12),
            }),
            span: sp(13, 5),
        }]),
        span: sp(12, 1),
    };
    let fail_ext = ExtendedModule {
        module: Module {
            name: "if_expr_fail".into(),
            structs: vec![],
            functions: vec![mismatch_fn],
        },
        enums: vec![],
        interfaces: vec![],
        impls: vec![],
    };
    let fail_rep = check_extended_module_v02(&fail_ext, &V02ModuleMeta::default());
    assert!(
        fail_rep.has_error(DiagnosticCode::E1006TypeMismatch),
        "mismatched `if` branches must fail with E1006, got: {:?}",
        fail_rep.diagnostics
    );
}

#[test]
fn diagnostics_display_exact_primitive_integer_widths() {
    use fermix_check::{
        EnumDef, EnumVariantDef, ExtendedModule, V02ModuleMeta, check_extended_module_v02,
    };

    let codec_err = EnumDef {
        name: "CodecErr".into(),
        variants: vec![EnumVariantDef {
            name: "Truncated".into(),
            payload: vec![],
            span: sp(2, 5),
        }],
        span: sp(1, 1),
    };
    let varint_decode = FnDef {
        name: "varint_decode_u64".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::Fallible {
            ok: Box::new(Type::U64),
            err: Box::new(Type::Enum("CodecErr".into())),
        },
        using: vec![],
        where_clauses: vec![],
        body: None,
        span: sp(4, 1),
    };
    let bad_caller = FnDef {
        name: "bad_caller".into(),
        abi: FnAbi::Fermix,
        params: vec![],
        ret_ty: Type::U64,
        using: vec![],
        where_clauses: vec![],
        body: Some(vec![
            Stmt::Let {
                name: "x".into(),
                mutable: false,
                ty: Some(Type::U64),
                value: Expr::Call {
                    callee: "varint_decode_u64".into(),
                    args: vec![],
                    span: sp(6, 18),
                },
                span: sp(6, 5),
            },
            Stmt::Return {
                value: Some(var("x", 7, 12)),
                span: sp(7, 5),
            },
        ]),
        span: sp(5, 1),
    };
    let ext = ExtendedModule {
        module: Module {
            name: "int_display".into(),
            structs: vec![],
            functions: vec![varint_decode, bad_caller],
        },
        enums: vec![codec_err],
        interfaces: vec![],
        impls: vec![],
    };
    let rep = check_extended_module_v02(&ext, &V02ModuleMeta::default());
    let e1006 = rep
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::E1006TypeMismatch)
        .expect("expected E1006TypeMismatch diagnostic");
    assert!(
        e1006
            .message
            .contains("expected `u64`, found `u64 ! CodecErr`"),
        "diagnostic must display exact `u64` type instead of `i64`, got: {}",
        e1006.message
    );
    assert!(
        !e1006.message.contains("i64"),
        "diagnostic must not collapse `u64` to `i64`, got: {}",
        e1006.message
    );

    // Verify all primitive integer widths format distinctly.
    let expected_names = [
        (Type::I8, "i8"),
        (Type::I16, "i16"),
        (Type::I32, "i32"),
        (Type::I64, "i64"),
        (Type::Isize, "isize"),
        (Type::U8, "u8"),
        (Type::U16, "u16"),
        (Type::U32, "u32"),
        (Type::U64, "u64"),
        (Type::Usize, "usize"),
    ];
    for (ty, expected) in expected_names {
        assert_eq!(ty.to_string(), expected);
    }
}

#[test]
fn s2_multi_capability_raw_block_checks_all_listed_capabilities() {
    // 1. Passing: `raw(Mem, Asm)` with `using(Mem, Asm)`
    let ok_mod = Module {
        name: "s2_raw_multi_ok".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "kernel_ok".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Mem, Capability::Asm],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![Stmt::RawBlock {
                caps: vec!["Mem".into(), "Asm".into()],
                body: vec![],
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let ok_report = check_module(&ok_mod);
    assert!(
        ok_report.is_ok(),
        "raw(Mem, Asm) with using(Mem, Asm) should pass, got: {:?}",
        ok_report.diagnostics
    );

    // 2. Failing: `raw(Mem, Asm)` with only `using(Mem)` -> E2007 for Asm
    let partial_mod = Module {
        name: "s2_raw_multi_partial".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "kernel_missing_asm".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![Capability::Mem],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![Stmt::RawBlock {
                caps: vec!["Mem".into(), "Asm".into()],
                body: vec![],
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let partial_report = check_module(&partial_mod);
    let e2007s: Vec<_> = partial_report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E2007MissingRawCapability)
        .collect();
    assert_eq!(
        e2007s.len(),
        1,
        "expected 1 E2007 for missing Asm, got: {:?}",
        partial_report.diagnostics
    );
    assert!(e2007s[0].message.contains("Asm"));

    // 3. Failing: `raw(Mem, Asm)` with no `using` -> 2 E2007 diagnostics (Mem and Asm)
    let none_mod = Module {
        name: "s2_raw_multi_none".into(),
        structs: vec![],
        functions: vec![FnDef {
            name: "kernel_missing_both".into(),
            params: vec![],
            ret_ty: Type::Unit,
            using: vec![],
            where_clauses: vec![],
            abi: FnAbi::Fermix,
            body: Some(vec![Stmt::RawBlock {
                caps: vec!["Mem".into(), "Asm".into()],
                body: vec![],
                span: sp(2, 5),
            }]),
            span: sp(1, 1),
        }],
    };
    let none_report = check_module(&none_mod);
    let both_e2007s: Vec<_> = none_report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::E2007MissingRawCapability)
        .collect();
    assert_eq!(
        both_e2007s.len(),
        2,
        "expected 2 E2007 for missing Mem and Asm, got: {:?}",
        none_report.diagnostics
    );
    assert!(both_e2007s.iter().any(|d| d.message.contains("Mem")));
    assert!(both_e2007s.iter().any(|d| d.message.contains("Asm")));
}
