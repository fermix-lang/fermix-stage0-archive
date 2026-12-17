use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fermix_abi::{AbiType, AbiVersion, FieldDef, PrimitiveType, StructDef, StructResilience};
use fermix_codegen::{
    Backend, BasicBlock, BinOp, C23Backend, CallTarget, CodegenOptions, CompileOptions, ConstValue,
    ExternFunctionDecl, ExternResilientDecl, Linkage, MirExternFn, MirFunction, MirLocal,
    MirModule, MirParam, MirType, Operand, ResilientStructMir, Rvalue, Statement, Terminator,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("fermix_codegen_{prefix}_{pid}_{id}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// E2E Test A:
/// Compiles a Fermix MIR program exercising `frozen struct`, `(ptr, len)` Slice,
/// register-friendly `Result<i64, u32>`, and `where` Trap assertions into a real
/// native executable, runs it, and verifies exit code and stdout output.
#[test]
fn e2e_native_executable_mir_features() {
    let dir = fresh_temp_dir("exe");
    let mut module = MirModule::new("app::demo", AbiVersion::V1_0);

    // frozen struct Point { tag: u8, x: i64, y: i32 } -> size 24, align 8, offsets 0, 8, 16
    module.frozen_structs.push(StructDef {
        module: "app::demo".to_string(),
        name: "Point".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("tag", AbiType::Primitive(PrimitiveType::U8)),
            FieldDef::public("x", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::public("y", AbiType::Primitive(PrimitiveType::I32)),
        ],
    });

    // Helper: safe_div(a: i64, b: i64) -> Result<i64, u32>
    let res_ty = MirType::Result {
        ok: Box::new(MirType::I64),
        err: Box::new(MirType::U32),
    };
    module.functions.push(MirFunction {
        name: "safe_div".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam {
                name: "a".to_string(),
                ty: MirType::I64,
                is_inout: false,
            },
            MirParam {
                name: "b".to_string(),
                ty: MirType::I64,
                is_inout: false,
            },
        ],
        ret_ty: res_ty.clone(),
        locals: vec![
            MirLocal {
                name: "is_zero".to_string(),
                ty: MirType::Bool,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "q".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "out".to_string(),
                ty: res_ty.clone(),
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![Statement::Assign {
                    dst: "is_zero".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Eq,
                        lhs: Operand::Local("b".to_string()),
                        rhs: Operand::Const(ConstValue::I64(0)),
                    },
                }],
                terminator: Terminator::Branch {
                    cond: Operand::Local("is_zero".to_string()),
                    then_bb: "err_bb".to_string(),
                    else_bb: "ok_bb".to_string(),
                },
            },
            BasicBlock {
                label: "err_bb".to_string(),
                statements: vec![Statement::Assign {
                    dst: "out".to_string(),
                    rvalue: Rvalue::MakeResultErr {
                        ok_ty: MirType::I64,
                        err_ty: MirType::U32,
                        value: Operand::Const(ConstValue::U32(404)),
                    },
                }],
                terminator: Terminator::Return(Some(Operand::Local("out".to_string()))),
            },
            BasicBlock {
                label: "ok_bb".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "q".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Div,
                            lhs: Operand::Local("a".to_string()),
                            rhs: Operand::Local("b".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "out".to_string(),
                        rvalue: Rvalue::MakeResultOk {
                            ok_ty: MirType::I64,
                            err_ty: MirType::U32,
                            value: Operand::Local("q".to_string()),
                        },
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Local("out".to_string()))),
            },
        ],
    });

    // Helper: sum_slice(s: Slice<i64>) -> i64
    module.functions.push(MirFunction {
        name: "sum_slice".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam {
            name: "s".to_string(),
            ty: MirType::Slice(Box::new(MirType::I64)),
            is_inout: false,
        }],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal {
                name: "i".to_string(),
                ty: MirType::Usize,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "n".to_string(),
                ty: MirType::Usize,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "acc".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "cond".to_string(),
                ty: MirType::Bool,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "elem".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "i".to_string(),
                        rvalue: Rvalue::Use(Operand::Const(ConstValue::Usize(0))),
                    },
                    Statement::Assign {
                        dst: "acc".to_string(),
                        rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(0))),
                    },
                    Statement::Assign {
                        dst: "n".to_string(),
                        rvalue: Rvalue::SliceLen(Operand::Local("s".to_string())),
                    },
                ],
                terminator: Terminator::Goto("loop_cond".to_string()),
            },
            BasicBlock {
                label: "loop_cond".to_string(),
                statements: vec![Statement::Assign {
                    dst: "cond".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Lt,
                        lhs: Operand::Local("i".to_string()),
                        rhs: Operand::Local("n".to_string()),
                    },
                }],
                terminator: Terminator::Branch {
                    cond: Operand::Local("cond".to_string()),
                    then_bb: "loop_body".to_string(),
                    else_bb: "loop_end".to_string(),
                },
            },
            BasicBlock {
                label: "loop_body".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "elem".to_string(),
                        rvalue: Rvalue::SliceIndex {
                            slice: Operand::Local("s".to_string()),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "acc".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("acc".to_string()),
                            rhs: Operand::Local("elem".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "i".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("i".to_string()),
                            rhs: Operand::Const(ConstValue::Usize(1)),
                        },
                    },
                ],
                terminator: Terminator::Goto("loop_cond".to_string()),
            },
            BasicBlock {
                label: "loop_end".to_string(),
                statements: vec![],
                terminator: Terminator::Return(Some(Operand::Local("acc".to_string()))),
            },
        ],
    });

    // Entry main
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal {
                name: "pt".to_string(),
                ty: MirType::FrozenStruct("Point".to_string()),
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "pt_x".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "arr".to_string(),
                ty: MirType::Array {
                    elem: Box::new(MirType::I64),
                    len: 4,
                },
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "sl".to_string(),
                ty: MirType::Slice(Box::new(MirType::I64)),
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "sum".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "r_ok".to_string(),
                ty: res_ty.clone(),
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "r_err".to_string(),
                ty: res_ty,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "is_ok".to_string(),
                ty: MirType::Bool,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "ok_val".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "err_code".to_string(),
                ty: MirType::U32,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "check_sum".to_string(),
                ty: MirType::Bool,
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "pt".to_string(),
                    rvalue: Rvalue::FrozenStructInit {
                        struct_name: "Point".to_string(),
                        fields: vec![
                            ("tag".to_string(), Operand::Const(ConstValue::U8(7))),
                            ("x".to_string(), Operand::Const(ConstValue::I64(1000))),
                            ("y".to_string(), Operand::Const(ConstValue::I32(-25))),
                        ],
                    },
                },
                Statement::Assign {
                    dst: "pt_x".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("pt".to_string()),
                        field: "x".to_string(),
                    },
                },
                Statement::ArraySet {
                    dst_array: "arr".to_string(),
                    index: Operand::Const(ConstValue::Usize(0)),
                    value: Operand::Const(ConstValue::I64(10)),
                },
                Statement::ArraySet {
                    dst_array: "arr".to_string(),
                    index: Operand::Const(ConstValue::Usize(1)),
                    value: Operand::Const(ConstValue::I64(20)),
                },
                Statement::ArraySet {
                    dst_array: "arr".to_string(),
                    index: Operand::Const(ConstValue::Usize(2)),
                    value: Operand::Const(ConstValue::I64(30)),
                },
                Statement::ArraySet {
                    dst_array: "arr".to_string(),
                    index: Operand::Const(ConstValue::Usize(3)),
                    value: Operand::Const(ConstValue::I64(40)),
                },
                Statement::Assign {
                    dst: "sl".to_string(),
                    rvalue: Rvalue::MakeSlice {
                        array_local: "arr".to_string(),
                        elem_ty: MirType::I64,
                        len: Operand::Const(ConstValue::Usize(4)),
                    },
                },
                Statement::Assign {
                    dst: "sum".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("sum_slice".to_string()),
                        args: vec![Operand::Local("sl".to_string())],
                    },
                },
                Statement::Assign {
                    dst: "check_sum".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Eq,
                        lhs: Operand::Local("sum".to_string()),
                        rhs: Operand::Const(ConstValue::I64(100)),
                    },
                },
                Statement::WhereTrap {
                    condition: Operand::Local("check_sum".to_string()),
                    message: "sum must equal 100".to_string(),
                },
                Statement::Assign {
                    dst: "r_ok".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("safe_div".to_string()),
                        args: vec![
                            Operand::Local("sum".to_string()),
                            Operand::Const(ConstValue::I64(4)),
                        ],
                    },
                },
                Statement::Assign {
                    dst: "is_ok".to_string(),
                    rvalue: Rvalue::ResultIsOk(Operand::Local("r_ok".to_string())),
                },
                Statement::WhereTrap {
                    condition: Operand::Local("is_ok".to_string()),
                    message: "safe_div(100, 4) must be Ok".to_string(),
                },
                Statement::Assign {
                    dst: "ok_val".to_string(),
                    rvalue: Rvalue::ResultUnwrapOk(Operand::Local("r_ok".to_string())),
                },
                Statement::Assign {
                    dst: "r_err".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("safe_div".to_string()),
                        args: vec![
                            Operand::Local("sum".to_string()),
                            Operand::Const(ConstValue::I64(0)),
                        ],
                    },
                },
                Statement::Assign {
                    dst: "err_code".to_string(),
                    rvalue: Rvalue::ResultUnwrapErr(Operand::Local("r_err".to_string())),
                },
                Statement::PrintLine {
                    label: "pt_x".to_string(),
                    value: Operand::Local("pt_x".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "slice_sum".to_string(),
                    value: Operand::Local("sum".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "div_ok".to_string(),
                    value: Operand::Local("ok_val".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "div_err".to_string(),
                    value: Operand::Local("err_code".to_string()),
                    ty: MirType::U32,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let exe_path = dir.join("fermix_demo_app");
    let artifact = backend
        .compile_module(
            &module,
            &CodegenOptions::default(),
            &CompileOptions::executable(&exe_path),
        )
        .expect("compile native executable");

    assert!(artifact.path.exists());
    let output = Command::new(&artifact.path)
        .output()
        .expect("run native executable");
    assert!(
        output.status.success(),
        "executable failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout, "pt_x=1000\nslice_sum=100\ndiv_ok=25\ndiv_err=404\n");

    let _ = fs::remove_dir_all(&dir);
}

/// Verifies that a failing `where` Trap assertion actually aborts the native binary
/// with a non-zero exit status and prints the expected FERMIX TRAP diagnostic.
#[test]
fn e2e_where_trap_aborts_on_violation() {
    let dir = fresh_temp_dir("trap");
    let mut module = MirModule::new("app::trap", AbiVersion::V1_0);
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal {
                name: "x".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "ok".to_string(),
                ty: MirType::Bool,
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "x".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(-5))),
                },
                Statement::Assign {
                    dst: "ok".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Gt,
                        lhs: Operand::Local("x".to_string()),
                        rhs: Operand::Const(ConstValue::I64(0)),
                    },
                },
                Statement::WhereTrap {
                    condition: Operand::Local("ok".to_string()),
                    message: "where clause violated: x must be positive".to_string(),
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let exe_path = dir.join("fermix_trap_test");
    let artifact = backend
        .compile_module(
            &module,
            &CodegenOptions::default(),
            &CompileOptions::executable(&exe_path),
        )
        .expect("compile trap executable");

    let output = Command::new(&artifact.path)
        .output()
        .expect("run trap executable");
    assert!(!output.status.success(), "expected trap abort");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("FERMIX TRAP: where clause violated: x must be positive"),
        "unexpected stderr: {stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Helper to construct the `bank` shared library MIR module for v1.0 or v1.1.
fn build_bank_library_module(v1_1: bool) -> MirModule {
    let version = if v1_1 {
        AbiVersion::V1_1
    } else {
        AbiVersion::V1_0
    };
    let mut lib = MirModule::new("bank", version);

    let (fields, default_inits) = if !v1_1 {
        // v1.0: size = 24 bytes (id@0, balance@8, tier@16 + 7 tail padding)
        (
            vec![
                FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
                FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
                FieldDef::public("tier", AbiType::Primitive(PrimitiveType::U8)),
            ],
            vec![],
        )
    } else {
        // v1.1: insert private fields BEFORE, BETWEEN, and AFTER public fields!
        // Concrete layout shifts completely:
        //   audit_magic@0 (u64), id@8 (u64), internal_salt@16 ([u64; 3], 24 bytes),
        //   balance@40 (i64), tier@48 (u8), trailing_guard@56 (u64) => total size = 64 bytes!
        (
            vec![
                FieldDef::private("audit_magic", AbiType::Primitive(PrimitiveType::U64)),
                FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
                FieldDef::private(
                    "internal_salt",
                    AbiType::Array {
                        elem: Box::new(AbiType::Primitive(PrimitiveType::U64)),
                        len: 3,
                    },
                ),
                FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
                FieldDef::public("tier", AbiType::Primitive(PrimitiveType::U8)),
                FieldDef::private("trailing_guard", AbiType::Primitive(PrimitiveType::U64)),
            ],
            vec![
                (
                    "audit_magic".to_string(),
                    ConstValue::U64(0xCAFE_BABE_1234_5678),
                ),
                (
                    "trailing_guard".to_string(),
                    ConstValue::U64(0x9999_8888_7777_6666),
                ),
            ],
        )
    };

    lib.resilient_structs.push(ResilientStructMir {
        def: StructDef {
            module: "bank".to_string(),
            name: "Account".to_string(),
            resilience: StructResilience::Resilient,
            fields,
        },
        default_inits,
        field_mir_types: Vec::new(),
    });

    // Exported: account_setup(self: Account*, id: u64, initial_balance: i64, tier: u8) -> Unit
    lib.functions.push(MirFunction {
        name: "account_setup".to_string(),
        linkage: Linkage::Exported,
        export_c: false,
        params: vec![
            MirParam {
                name: "self_ptr".to_string(),
                ty: MirType::ResilientHandle("Account".to_string()),
                is_inout: false,
            },
            MirParam {
                name: "id".to_string(),
                ty: MirType::U64,
                is_inout: false,
            },
            MirParam {
                name: "initial_balance".to_string(),
                ty: MirType::I64,
                is_inout: false,
            },
            MirParam {
                name: "tier".to_string(),
                ty: MirType::U8,
                is_inout: false,
            },
        ],
        ret_ty: MirType::Unit,
        locals: vec![],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::ResilientLocalFieldSet {
                    self_ptr: Operand::Local("self_ptr".to_string()),
                    struct_name: "Account".to_string(),
                    field: "id".to_string(),
                    value: Operand::Local("id".to_string()),
                },
                Statement::ResilientLocalFieldSet {
                    self_ptr: Operand::Local("self_ptr".to_string()),
                    struct_name: "Account".to_string(),
                    field: "balance".to_string(),
                    value: Operand::Local("initial_balance".to_string()),
                },
                Statement::ResilientLocalFieldSet {
                    self_ptr: Operand::Local("self_ptr".to_string()),
                    struct_name: "Account".to_string(),
                    field: "tier".to_string(),
                    value: Operand::Local("tier".to_string()),
                },
            ],
            terminator: Terminator::Return(None),
        }],
    });

    // Exported: account_deposit(self: Account*, amount: i64) -> i64
    lib.functions.push(MirFunction {
        name: "account_deposit".to_string(),
        linkage: Linkage::Exported,
        export_c: false,
        params: vec![
            MirParam {
                name: "self_ptr".to_string(),
                ty: MirType::ResilientHandle("Account".to_string()),
                is_inout: false,
            },
            MirParam {
                name: "amount".to_string(),
                ty: MirType::I64,
                is_inout: false,
            },
        ],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal {
                name: "positive".to_string(),
                ty: MirType::Bool,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "cur".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "next".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "positive".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Gt,
                        lhs: Operand::Local("amount".to_string()),
                        rhs: Operand::Const(ConstValue::I64(0)),
                    },
                },
                Statement::WhereTrap {
                    condition: Operand::Local("positive".to_string()),
                    message: "deposit amount must be > 0".to_string(),
                },
                Statement::Assign {
                    dst: "cur".to_string(),
                    rvalue: Rvalue::ResilientLocalFieldGet {
                        self_ptr: Operand::Local("self_ptr".to_string()),
                        struct_name: "Account".to_string(),
                        field: "balance".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "next".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("cur".to_string()),
                        rhs: Operand::Local("amount".to_string()),
                    },
                },
                Statement::ResilientLocalFieldSet {
                    self_ptr: Operand::Local("self_ptr".to_string()),
                    struct_name: "Account".to_string(),
                    field: "balance".to_string(),
                    value: Operand::Local("next".to_string()),
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("next".to_string()))),
        }],
    });

    // Exported: account_summary(self: Account*) -> i64
    // In v1.1, also verifies private `audit_magic` and `trailing_guard` invariants via `where` trap!
    let mut summary_locals = vec![
        MirLocal {
            name: "id_val".to_string(),
            ty: MirType::U64,
            uninit: false,
            heap_aligned: false,
        },
        MirLocal {
            name: "bal_val".to_string(),
            ty: MirType::I64,
            uninit: false,
            heap_aligned: false,
        },
        MirLocal {
            name: "tier_val".to_string(),
            ty: MirType::U8,
            uninit: false,
            heap_aligned: false,
        },
        MirLocal {
            name: "t1".to_string(),
            ty: MirType::I64,
            uninit: false,
            heap_aligned: false,
        },
        MirLocal {
            name: "res".to_string(),
            ty: MirType::I64,
            uninit: false,
            heap_aligned: false,
        },
    ];
    let mut summary_stmts = Vec::new();
    if v1_1 {
        summary_locals.push(MirLocal {
            name: "magic".to_string(),
            ty: MirType::U64,
            uninit: false,
            heap_aligned: false,
        });
        summary_locals.push(MirLocal {
            name: "magic_ok".to_string(),
            ty: MirType::Bool,
            uninit: false,
            heap_aligned: false,
        });
        summary_locals.push(MirLocal {
            name: "guard".to_string(),
            ty: MirType::U64,
            uninit: false,
            heap_aligned: false,
        });
        summary_locals.push(MirLocal {
            name: "guard_ok".to_string(),
            ty: MirType::Bool,
            uninit: false,
            heap_aligned: false,
        });
        summary_stmts.push(Statement::Assign {
            dst: "magic".to_string(),
            rvalue: Rvalue::ResilientLocalFieldGet {
                self_ptr: Operand::Local("self_ptr".to_string()),
                struct_name: "Account".to_string(),
                field: "audit_magic".to_string(),
            },
        });
        summary_stmts.push(Statement::Assign {
            dst: "magic_ok".to_string(),
            rvalue: Rvalue::Binary {
                op: BinOp::Eq,
                lhs: Operand::Local("magic".to_string()),
                rhs: Operand::Const(ConstValue::U64(0xCAFE_BABE_1234_5678)),
            },
        });
        summary_stmts.push(Statement::WhereTrap {
            condition: Operand::Local("magic_ok".to_string()),
            message: "v1.1 private audit_magic corrupted".to_string(),
        });
        summary_stmts.push(Statement::Assign {
            dst: "guard".to_string(),
            rvalue: Rvalue::ResilientLocalFieldGet {
                self_ptr: Operand::Local("self_ptr".to_string()),
                struct_name: "Account".to_string(),
                field: "trailing_guard".to_string(),
            },
        });
        summary_stmts.push(Statement::Assign {
            dst: "guard_ok".to_string(),
            rvalue: Rvalue::Binary {
                op: BinOp::Eq,
                lhs: Operand::Local("guard".to_string()),
                rhs: Operand::Const(ConstValue::U64(0x9999_8888_7777_6666)),
            },
        });
        summary_stmts.push(Statement::WhereTrap {
            condition: Operand::Local("guard_ok".to_string()),
            message: "v1.1 private trailing_guard corrupted".to_string(),
        });
    }

    summary_stmts.extend([
        Statement::Assign {
            dst: "id_val".to_string(),
            rvalue: Rvalue::ResilientLocalFieldGet {
                self_ptr: Operand::Local("self_ptr".to_string()),
                struct_name: "Account".to_string(),
                field: "id".to_string(),
            },
        },
        Statement::Assign {
            dst: "bal_val".to_string(),
            rvalue: Rvalue::ResilientLocalFieldGet {
                self_ptr: Operand::Local("self_ptr".to_string()),
                struct_name: "Account".to_string(),
                field: "balance".to_string(),
            },
        },
        Statement::Assign {
            dst: "tier_val".to_string(),
            rvalue: Rvalue::ResilientLocalFieldGet {
                self_ptr: Operand::Local("self_ptr".to_string()),
                struct_name: "Account".to_string(),
                field: "tier".to_string(),
            },
        },
        Statement::Assign {
            dst: "t1".to_string(),
            rvalue: Rvalue::Binary {
                op: BinOp::Add,
                lhs: Operand::Local("bal_val".to_string()),
                rhs: Operand::Local("id_val".to_string()),
            },
        },
        Statement::Assign {
            dst: "res".to_string(),
            rvalue: Rvalue::Binary {
                op: BinOp::Add,
                lhs: Operand::Local("t1".to_string()),
                rhs: Operand::Local("tier_val".to_string()),
            },
        },
    ]);

    lib.functions.push(MirFunction {
        name: "account_summary".to_string(),
        linkage: Linkage::Exported,
        export_c: false,
        params: vec![MirParam {
            name: "self_ptr".to_string(),
            ty: MirType::ResilientHandle("Account".to_string()),
            is_inout: false,
        }],
        ret_ty: MirType::I64,
        locals: summary_locals,
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: summary_stmts,
            terminator: Terminator::Return(Some(Operand::Local("res".to_string()))),
        }],
    });

    lib
}

/// E2E Test B:
/// Real Stable ABI Dynamic Library Evolution Test:
/// 1. Compile v1.0 `libbank_abi.so` exporting `resilient struct Account` (24 bytes).
/// 2. Compile `bank_client` linking against `libbank_abi.so` with zero knowledge of concrete layout.
/// 3. Run `bank_client` against v1.0 `.so` and verify exact output (`vwt_size=24`).
/// 4. Add private fields BEFORE, BETWEEN, and AFTER public fields to `Account` (growing it to 64 bytes
///    and shifting every public field offset), and recompile ONLY `libbank_abi.so` (v1.1).
/// 5. WITHOUT recompiling `bank_client`, run it directly against v1.1 `.so` and verify
///    it dynamically sees `vwt_size=64` and produces 100% identical logical results with zero crashes.
#[test]
fn e2e_stable_abi_resilient_struct_dynamic_library_evolution() {
    let dir = fresh_temp_dir("abi_evolution");
    let so_path = dir.join("libbank_abi.so");
    let client_path = dir.join("bank_client");
    let backend = C23Backend::new();

    // Step 1: Compile v1.0 shared library
    let lib_v1_0 = build_bank_library_module(false);
    backend
        .compile_module(
            &lib_v1_0,
            &CodegenOptions::default(),
            &CompileOptions::shared_library(&so_path),
        )
        .expect("compile libbank_abi.so v1.0");
    assert!(so_path.exists());

    // Step 2: Build client MIR importing `Account` opaquely from `bank`
    let mut client = MirModule::new("client", AbiVersion::V1_0);
    client.extern_resilient_structs.push(ExternResilientDecl {
        module: "bank".to_string(),
        name: "Account".to_string(),
        abi_version: AbiVersion::V1_0,
        public_fields: vec![
            ("id".to_string(), MirType::U64),
            ("balance".to_string(), MirType::I64),
            ("tier".to_string(), MirType::U8),
        ],
    });
    client.extern_functions.push(ExternFunctionDecl {
        module: "bank".to_string(),
        name: "account_setup".to_string(),
        abi_version: AbiVersion::V1_0,
        params: vec![
            MirType::ResilientHandle("Account".to_string()),
            MirType::U64,
            MirType::I64,
            MirType::U8,
        ],
        ret_ty: MirType::Unit,
    });
    client.extern_functions.push(ExternFunctionDecl {
        module: "bank".to_string(),
        name: "account_deposit".to_string(),
        abi_version: AbiVersion::V1_0,
        params: vec![
            MirType::ResilientHandle("Account".to_string()),
            MirType::I64,
        ],
        ret_ty: MirType::I64,
    });
    client.extern_functions.push(ExternFunctionDecl {
        module: "bank".to_string(),
        name: "account_summary".to_string(),
        abi_version: AbiVersion::V1_0,
        params: vec![MirType::ResilientHandle("Account".to_string())],
        ret_ty: MirType::I64,
    });

    client.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal {
                name: "vwt_size".to_string(),
                ty: MirType::Usize,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "vwt_align".to_string(),
                ty: MirType::Usize,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "acc".to_string(),
                ty: MirType::ResilientHandle("Account".to_string()),
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "acc_clone".to_string(),
                ty: MirType::ResilientHandle("Account".to_string()),
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "new_bal".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "clone_bal".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "orig_bal".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "id_val".to_string(),
                ty: MirType::U64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "tier_val".to_string(),
                ty: MirType::U8,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "summary".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "vwt_size".to_string(),
                    rvalue: Rvalue::ResilientRuntimeSize {
                        struct_name: "Account".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "vwt_align".to_string(),
                    rvalue: Rvalue::ResilientRuntimeAlign {
                        struct_name: "Account".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "acc".to_string(),
                    rvalue: Rvalue::ResilientAllocDefault {
                        struct_name: "Account".to_string(),
                    },
                },
                Statement::CallVoid {
                    target: CallTarget::Extern {
                        module: "bank".to_string(),
                        name: "account_setup".to_string(),
                    },
                    args: vec![
                        Operand::Local("acc".to_string()),
                        Operand::Const(ConstValue::U64(42)),
                        Operand::Const(ConstValue::I64(1000)),
                        Operand::Const(ConstValue::U8(3)),
                    ],
                },
                Statement::Assign {
                    dst: "new_bal".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Extern {
                            module: "bank".to_string(),
                            name: "account_deposit".to_string(),
                        },
                        args: vec![
                            Operand::Local("acc".to_string()),
                            Operand::Const(ConstValue::I64(250)),
                        ],
                    },
                },
                // Clone via VWT (deep copy of concrete resilient bytes, including hidden private fields)
                Statement::Assign {
                    dst: "acc_clone".to_string(),
                    rvalue: Rvalue::ResilientClone {
                        struct_name: "Account".to_string(),
                        src: Operand::Local("acc".to_string()),
                    },
                },
                // Mutate clone via exported field setter
                Statement::ResilientExternFieldSet {
                    handle: Operand::Local("acc_clone".to_string()),
                    struct_name: "Account".to_string(),
                    field: "balance".to_string(),
                    value: Operand::Const(ConstValue::I64(1550)),
                },
                Statement::Assign {
                    dst: "clone_bal".to_string(),
                    rvalue: Rvalue::ResilientExternFieldGet {
                        handle: Operand::Local("acc_clone".to_string()),
                        struct_name: "Account".to_string(),
                        field: "balance".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "orig_bal".to_string(),
                    rvalue: Rvalue::ResilientExternFieldGet {
                        handle: Operand::Local("acc".to_string()),
                        struct_name: "Account".to_string(),
                        field: "balance".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "id_val".to_string(),
                    rvalue: Rvalue::ResilientExternFieldGet {
                        handle: Operand::Local("acc".to_string()),
                        struct_name: "Account".to_string(),
                        field: "id".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "tier_val".to_string(),
                    rvalue: Rvalue::ResilientExternFieldGet {
                        handle: Operand::Local("acc".to_string()),
                        struct_name: "Account".to_string(),
                        field: "tier".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "summary".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Extern {
                            module: "bank".to_string(),
                            name: "account_summary".to_string(),
                        },
                        args: vec![Operand::Local("acc".to_string())],
                    },
                },
                Statement::PrintLine {
                    label: "vwt_size".to_string(),
                    value: Operand::Local("vwt_size".to_string()),
                    ty: MirType::Usize,
                },
                Statement::PrintLine {
                    label: "vwt_align".to_string(),
                    value: Operand::Local("vwt_align".to_string()),
                    ty: MirType::Usize,
                },
                Statement::PrintLine {
                    label: "id".to_string(),
                    value: Operand::Local("id_val".to_string()),
                    ty: MirType::U64,
                },
                Statement::PrintLine {
                    label: "balance".to_string(),
                    value: Operand::Local("new_bal".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "clone_balance".to_string(),
                    value: Operand::Local("clone_bal".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "orig_after_clone".to_string(),
                    value: Operand::Local("orig_bal".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "tier".to_string(),
                    value: Operand::Local("tier_val".to_string()),
                    ty: MirType::U8,
                },
                Statement::PrintLine {
                    label: "summary".to_string(),
                    value: Operand::Local("summary".to_string()),
                    ty: MirType::I64,
                },
                Statement::ResilientDestroy {
                    handle: Operand::Local("acc_clone".to_string()),
                    struct_name: "Account".to_string(),
                },
                Statement::ResilientDestroy {
                    handle: Operand::Local("acc".to_string()),
                    struct_name: "Account".to_string(),
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let mut client_opts = CompileOptions::executable(&client_path);
    client_opts.library_search_paths.push(dir.clone());
    client_opts.rpaths.push(dir.clone());
    client_opts.link_libraries.push("bank_abi".to_string());

    backend
        .compile_module(&client, &CodegenOptions::default(), &client_opts)
        .expect("compile bank_client against v1.0 .so");

    // Step 3: Run bank_client against v1.0 libbank_abi.so
    let out_v1_0 = Command::new(&client_path)
        .output()
        .expect("run bank_client against v1.0");
    assert!(
        out_v1_0.status.success(),
        "v1.0 run failed: stderr={}",
        String::from_utf8_lossy(&out_v1_0.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_v1_0.stdout),
        "vwt_size=24\nvwt_align=8\nid=42\nbalance=1250\nclone_balance=1550\norig_after_clone=1250\ntier=3\nsummary=1295\n"
    );

    // Snapshot client binary bytes to prove it is NOT recompiled
    let client_bytes_before = fs::read(&client_path).expect("read client binary");

    // Step 4: Evolve `Account` to v1.1 (add private fields before, between, and after public fields)
    // and recompile ONLY `libbank_abi.so` in place!
    let lib_v1_1 = build_bank_library_module(true);
    backend
        .compile_module(
            &lib_v1_1,
            &CodegenOptions::default(),
            &CompileOptions::shared_library(&so_path),
        )
        .expect("compile libbank_abi.so v1.1");

    // Confirm client binary was untouched
    let client_bytes_after = fs::read(&client_path).expect("read client binary after");
    assert_eq!(client_bytes_before, client_bytes_after);

    // Step 5: Run the EXACT SAME pre-compiled `bank_client` against v1.1 `.so`!
    let out_v1_1 = Command::new(&client_path)
        .output()
        .expect("run bank_client against v1.1 without recompilation");
    assert!(
        out_v1_1.status.success(),
        "v1.1 run failed: stderr={}",
        String::from_utf8_lossy(&out_v1_1.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_v1_1.stdout),
        "vwt_size=64\nvwt_align=8\nid=42\nbalance=1250\nclone_balance=1550\norig_after_clone=1250\ntier=3\nsummary=1295\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// E2E Test C:
/// Verifies exclusive non-aliasing `inout` parameters (`T *restrict`):
/// - `swap(inout a: i64, inout b: i64)` swaps caller locals in place
/// - `shift_point(inout pt: Point, dx: i64, dy: i64)` reads and mutates a `frozen struct`
///   via `FrozenFieldGet` and `FrozenFieldSet`
/// - Generated C23 code contains `restrict` qualifiers and automatic `&local` call-site passing.
#[test]
fn e2e_inout_restrict_swap_and_mutate() {
    let dir = fresh_temp_dir("inout_restrict");
    let mut module = MirModule::new("app::inout_demo", AbiVersion::V1_0);

    module.frozen_structs.push(StructDef {
        module: "app::inout_demo".to_string(),
        name: "Point".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("x", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::public("y", AbiType::Primitive(PrimitiveType::I64)),
        ],
    });

    // swap(inout a: i64, inout b: i64) -> Unit
    module.functions.push(MirFunction {
        name: "swap".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::inout("a", MirType::I64),
            MirParam::inout("b", MirType::I64),
        ],
        ret_ty: MirType::Unit,
        locals: vec![MirLocal::new("tmp", MirType::I64)],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "tmp".to_string(),
                    rvalue: Rvalue::Use(Operand::Local("a".to_string())),
                },
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Use(Operand::Local("b".to_string())),
                },
                Statement::Assign {
                    dst: "b".to_string(),
                    rvalue: Rvalue::Use(Operand::Local("tmp".to_string())),
                },
            ],
            terminator: Terminator::Return(None),
        }],
    });

    // shift_point(inout pt: Point, dx: i64, dy: i64) -> Unit
    module.functions.push(MirFunction {
        name: "shift_point".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::inout("pt", MirType::FrozenStruct("Point".to_string())),
            MirParam::new("dx", MirType::I64),
            MirParam::new("dy", MirType::I64),
        ],
        ret_ty: MirType::Unit,
        locals: vec![
            MirLocal::new("cur_x", MirType::I64),
            MirLocal::new("cur_y", MirType::I64),
            MirLocal::new("new_x", MirType::I64),
            MirLocal::new("new_y", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "cur_x".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("pt".to_string()),
                        field: "x".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "cur_y".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("pt".to_string()),
                        field: "y".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "new_x".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("cur_x".to_string()),
                        rhs: Operand::Local("dx".to_string()),
                    },
                },
                Statement::Assign {
                    dst: "new_y".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("cur_y".to_string()),
                        rhs: Operand::Local("dy".to_string()),
                    },
                },
                Statement::FrozenFieldSet {
                    dst_struct: "pt".to_string(),
                    field: "x".to_string(),
                    value: Operand::Local("new_x".to_string()),
                },
                Statement::FrozenFieldSet {
                    dst_struct: "pt".to_string(),
                    field: "y".to_string(),
                    value: Operand::Local("new_y".to_string()),
                },
            ],
            terminator: Terminator::Return(None),
        }],
    });

    // main() -> i32
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("a", MirType::I64),
            MirLocal::new("b", MirType::I64),
            MirLocal::new("pt", MirType::FrozenStruct("Point".to_string())),
            MirLocal::new("pt_x", MirType::I64),
            MirLocal::new("pt_y", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(10))),
                },
                Statement::Assign {
                    dst: "b".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(99))),
                },
                Statement::CallVoid {
                    target: CallTarget::Local("swap".to_string()),
                    args: vec![
                        Operand::Local("a".to_string()),
                        Operand::Local("b".to_string()),
                    ],
                },
                Statement::Assign {
                    dst: "pt".to_string(),
                    rvalue: Rvalue::FrozenStructInit {
                        struct_name: "Point".to_string(),
                        fields: vec![
                            ("x".to_string(), Operand::Const(ConstValue::I64(3))),
                            ("y".to_string(), Operand::Const(ConstValue::I64(4))),
                        ],
                    },
                },
                Statement::CallVoid {
                    target: CallTarget::Local("shift_point".to_string()),
                    args: vec![
                        Operand::Local("pt".to_string()),
                        Operand::Const(ConstValue::I64(7)),
                        Operand::Const(ConstValue::I64(16)),
                    ],
                },
                Statement::Assign {
                    dst: "pt_x".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("pt".to_string()),
                        field: "x".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "pt_y".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("pt".to_string()),
                        field: "y".to_string(),
                    },
                },
                Statement::PrintLine {
                    label: "a".to_string(),
                    value: Operand::Local("a".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "b".to_string(),
                    value: Operand::Local("b".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "pt_x".to_string(),
                    value: Operand::Local("pt_x".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "pt_y".to_string(),
                    value: Operand::Local("pt_y".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23 for inout_restrict");

    assert!(
        unit.source_code.contains("int64_t * FMX_RESTRICT a"),
        "expected `int64_t *restrict a` in generated C23:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("int64_t * FMX_RESTRICT b"),
        "expected `int64_t *restrict b` in generated C23:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code
            .contains("fermix_frozen_Point * FMX_RESTRICT pt"),
        "expected `fermix_frozen_Point *restrict pt` in generated C23:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("&a, &b"),
        "expected automatic `&a, &b` at swap call site:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("pt->x ="),
        "expected `pt->x =` for FrozenFieldSet on inout struct:\n{}",
        unit.source_code
    );

    let exe_path = dir.join("fermix_inout_demo");
    let artifact = backend
        .compile_artifact(&unit, &CompileOptions::executable(&exe_path))
        .expect("compile inout native executable");

    let output = Command::new(&artifact.path)
        .output()
        .expect("run inout executable");
    assert!(
        output.status.success(),
        "inout executable failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "a=99\nb=10\npt_x=10\npt_y=20\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// E2E Test D:
/// Verifies structured `ForRange` counted loops, `UninitBuf` (`uninit: true`) zero-blind-zeroing,
/// and release optimization options (`opt_level = 3`, `native_cpu = true`) compile with zero
/// warnings and produce exact results.
#[test]
fn e2e_structured_for_range_release_build() {
    let dir = fresh_temp_dir("for_range_release");
    let mut module = MirModule::new("app::for_range_demo", AbiVersion::V1_0);

    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::uninit_buf(
                "buf",
                MirType::Array {
                    elem: Box::new(MirType::I64),
                    len: 1024,
                },
            ),
            MirLocal::new("sl", MirType::Slice(Box::new(MirType::I64))),
            MirLocal::new("val", MirType::I64),
            MirLocal::new("tmp", MirType::I64),
            MirLocal::new("elem", MirType::I64),
            MirLocal::new("sum", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                // Fill uninit buffer via structured ForRange: buf[i] = i * 3 + 1
                Statement::ForRange {
                    var: "i".to_string(),
                    start: Operand::Const(ConstValue::I64(0)),
                    end: Operand::Const(ConstValue::I64(1024)),
                    body: vec![
                        Statement::Assign {
                            dst: "tmp".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Mul,
                                lhs: Operand::Local("i".to_string()),
                                rhs: Operand::Const(ConstValue::I64(3)),
                            },
                        },
                        Statement::Assign {
                            dst: "val".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Local("tmp".to_string()),
                                rhs: Operand::Const(ConstValue::I64(1)),
                            },
                        },
                        Statement::ArraySet {
                            dst_array: "buf".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Local("val".to_string()),
                        },
                    ],
                },
                Statement::Assign {
                    dst: "sl".to_string(),
                    rvalue: Rvalue::MakeSlice {
                        array_local: "buf".to_string(),
                        elem_ty: MirType::I64,
                        len: Operand::Const(ConstValue::Usize(1024)),
                    },
                },
                Statement::Assign {
                    dst: "sum".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(0))),
                },
                // Sum all elements via a second structured ForRange loop
                Statement::ForRange {
                    var: "j".to_string(),
                    start: Operand::Const(ConstValue::Usize(0)),
                    end: Operand::Const(ConstValue::Usize(1024)),
                    body: vec![
                        Statement::Assign {
                            dst: "elem".to_string(),
                            rvalue: Rvalue::SliceIndex {
                                slice: Operand::Local("sl".to_string()),
                                index: Operand::Local("j".to_string()),
                            },
                        },
                        Statement::Assign {
                            dst: "sum".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Local("sum".to_string()),
                                rhs: Operand::Local("elem".to_string()),
                            },
                        },
                    ],
                },
                Statement::PrintLine {
                    label: "sum".to_string(),
                    value: Operand::Local("sum".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23 for ForRange");

    assert!(
        unit.source_code.contains("int64_t buf[1024];"),
        "expected uninitialized `int64_t buf[1024];` without `= {{0}}`:\n{}",
        unit.source_code
    );
    assert!(
        !unit.source_code.contains("int64_t buf[1024] = {0};"),
        "uninit buffer must not emit redundant zero-initialization"
    );
    assert!(
        unit.source_code.contains("FERMIX_LOOP_VECTORIZE"),
        "expected vectorization hint on structured ForRange loop"
    );
    assert!(
        unit.source_code.contains("for (int64_t i ="),
        "expected structured C23 for-loop lowering"
    );

    let exe_path = dir.join("fermix_for_range_release");
    let mut compile_opts = CompileOptions::executable(&exe_path);
    compile_opts.opt_level = 3;
    compile_opts.native_cpu = true;

    let artifact = backend
        .compile_artifact(&unit, &compile_opts)
        .expect("compile ForRange release executable with -O3 -march=native");

    let output = Command::new(&artifact.path)
        .output()
        .expect("run ForRange release executable");
    assert!(
        output.status.success(),
        "ForRange executable failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    // sum_{i=0}^{1023} (3*i + 1) = 3 * (1023 * 1024 / 2) + 1024 = 1572352
    assert_eq!(String::from_utf8_lossy(&output.stdout), "sum=1572352\n");

    let _ = fs::remove_dir_all(&dir);
}

/// E2E Test E:
/// Verifies SoA `frozen struct` array-field indexing (`FrozenFieldIndexGet` /
/// `FrozenFieldIndexSet`), `ArrayGet`, 64-byte aligned heap allocation (`MirLocal::heap_aligned`),
/// automatic pointer forwarding to `inout` (`*restrict`), `ForRange` (`FERMIX_LOOP_VECTORIZE`)
/// auto-vectorization, and automatic `free(...)` before `return` on a 1,000,000-particle
/// `f32` physics simulation (~22.9 MiB struct, far exceeding the 8 MiB default stack limit)
/// compiled with `-O3 -march=native -flto`.
#[test]
fn e2e_soa_million_particles_aligned_vectorized() {
    const N: usize = 1_000_000;
    let dir = fresh_temp_dir("soa_million_particles");
    let mut module = MirModule::new("app::soa_physics", AbiVersion::V1_0);

    let f32_arr = || AbiType::Array {
        elem: Box::new(AbiType::Primitive(PrimitiveType::F32)),
        len: N,
    };

    // 6 * 1_000_000 * 4 bytes = 24_000_000 bytes (~22.9 MiB)
    module.frozen_structs.push(StructDef {
        module: "app::soa_physics".to_string(),
        name: "ParticleSoA".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("x", f32_arr()),
            FieldDef::public("y", f32_arr()),
            FieldDef::public("z", f32_arr()),
            FieldDef::public("vx", f32_arr()),
            FieldDef::public("vy", f32_arr()),
            FieldDef::public("vz", f32_arr()),
        ],
    });

    // step_particles(inout soa: ParticleSoA, dt: f32) -> Unit
    module.functions.push(MirFunction {
        name: "step_particles".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::inout("soa", MirType::FrozenStruct("ParticleSoA".to_string())),
            MirParam::new("dt", MirType::F32),
        ],
        ret_ty: MirType::Unit,
        locals: vec![
            MirLocal::new("px", MirType::F32),
            MirLocal::new("py", MirType::F32),
            MirLocal::new("pz", MirType::F32),
            MirLocal::new("pvx", MirType::F32),
            MirLocal::new("pvy", MirType::F32),
            MirLocal::new("pvz", MirType::F32),
            MirLocal::new("dx", MirType::F32),
            MirLocal::new("dy", MirType::F32),
            MirLocal::new("dz", MirType::F32),
            MirLocal::new("nx", MirType::F32),
            MirLocal::new("ny", MirType::F32),
            MirLocal::new("nz", MirType::F32),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![Statement::ForRange {
                var: "i".to_string(),
                start: Operand::Const(ConstValue::Usize(0)),
                end: Operand::Const(ConstValue::Usize(N)),
                body: vec![
                    Statement::Assign {
                        dst: "px".to_string(),
                        rvalue: Rvalue::FrozenFieldIndexGet {
                            target: Operand::Local("soa".to_string()),
                            field: "x".to_string(),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "pvx".to_string(),
                        rvalue: Rvalue::FrozenFieldIndexGet {
                            target: Operand::Local("soa".to_string()),
                            field: "vx".to_string(),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "dx".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Local("pvx".to_string()),
                            rhs: Operand::Local("dt".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "nx".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("px".to_string()),
                            rhs: Operand::Local("dx".to_string()),
                        },
                    },
                    Statement::FrozenFieldIndexSet {
                        dst_struct: "soa".to_string(),
                        field: "x".to_string(),
                        index: Operand::Local("i".to_string()),
                        value: Operand::Local("nx".to_string()),
                    },
                    Statement::Assign {
                        dst: "py".to_string(),
                        rvalue: Rvalue::FrozenFieldIndexGet {
                            target: Operand::Local("soa".to_string()),
                            field: "y".to_string(),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "pvy".to_string(),
                        rvalue: Rvalue::FrozenFieldIndexGet {
                            target: Operand::Local("soa".to_string()),
                            field: "vy".to_string(),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "dy".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Local("pvy".to_string()),
                            rhs: Operand::Local("dt".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "ny".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("py".to_string()),
                            rhs: Operand::Local("dy".to_string()),
                        },
                    },
                    Statement::FrozenFieldIndexSet {
                        dst_struct: "soa".to_string(),
                        field: "y".to_string(),
                        index: Operand::Local("i".to_string()),
                        value: Operand::Local("ny".to_string()),
                    },
                    Statement::Assign {
                        dst: "pz".to_string(),
                        rvalue: Rvalue::FrozenFieldIndexGet {
                            target: Operand::Local("soa".to_string()),
                            field: "z".to_string(),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "pvz".to_string(),
                        rvalue: Rvalue::FrozenFieldIndexGet {
                            target: Operand::Local("soa".to_string()),
                            field: "vz".to_string(),
                            index: Operand::Local("i".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "dz".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Local("pvz".to_string()),
                            rhs: Operand::Local("dt".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "nz".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("pz".to_string()),
                            rhs: Operand::Local("dz".to_string()),
                        },
                    },
                    Statement::FrozenFieldIndexSet {
                        dst_struct: "soa".to_string(),
                        field: "z".to_string(),
                        index: Operand::Local("i".to_string()),
                        value: Operand::Local("nz".to_string()),
                    },
                ],
            }],
            terminator: Terminator::Return(None),
        }],
    });

    // main() -> i32
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::heap_aligned("soa", MirType::FrozenStruct("ParticleSoA".to_string())),
            MirLocal::new(
                "samples",
                MirType::Array {
                    elem: Box::new(MirType::F32),
                    len: 3,
                },
            ),
            MirLocal::new("s0", MirType::F32),
            MirLocal::new("s1", MirType::F32),
            MirLocal::new("s2", MirType::F32),
            MirLocal::new("sum_samples", MirType::F32),
            MirLocal::new("elem", MirType::F32),
            MirLocal::new("first_x", MirType::F32),
            MirLocal::new("mid_y", MirType::F32),
            MirLocal::new("last_z", MirType::F32),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                // Initialize all 1,000,000 particles directly on the 64-byte aligned heap SoA
                Statement::ForRange {
                    var: "i".to_string(),
                    start: Operand::Const(ConstValue::Usize(0)),
                    end: Operand::Const(ConstValue::Usize(N)),
                    body: vec![
                        Statement::FrozenFieldIndexSet {
                            dst_struct: "soa".to_string(),
                            field: "x".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Const(ConstValue::F32(1.0)),
                        },
                        Statement::FrozenFieldIndexSet {
                            dst_struct: "soa".to_string(),
                            field: "y".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Const(ConstValue::F32(2.0)),
                        },
                        Statement::FrozenFieldIndexSet {
                            dst_struct: "soa".to_string(),
                            field: "z".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Const(ConstValue::F32(3.0)),
                        },
                        Statement::FrozenFieldIndexSet {
                            dst_struct: "soa".to_string(),
                            field: "vx".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Const(ConstValue::F32(0.5)),
                        },
                        Statement::FrozenFieldIndexSet {
                            dst_struct: "soa".to_string(),
                            field: "vy".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Const(ConstValue::F32(-0.25)),
                        },
                        Statement::FrozenFieldIndexSet {
                            dst_struct: "soa".to_string(),
                            field: "vz".to_string(),
                            index: Operand::Local("i".to_string()),
                            value: Operand::Const(ConstValue::F32(1.5)),
                        },
                    ],
                },
                // Perform 4 physics steps with dt = 0.5f (total dt = 2.0f)
                Statement::ForRange {
                    var: "step".to_string(),
                    start: Operand::Const(ConstValue::Usize(0)),
                    end: Operand::Const(ConstValue::Usize(4)),
                    body: vec![Statement::CallVoid {
                        target: CallTarget::Local("step_particles".to_string()),
                        args: vec![
                            Operand::Local("soa".to_string()),
                            Operand::Const(ConstValue::F32(0.5)),
                        ],
                    }],
                },
                // Sample first, middle, and last particles via FrozenFieldIndexGet
                Statement::Assign {
                    dst: "first_x".to_string(),
                    rvalue: Rvalue::FrozenFieldIndexGet {
                        target: Operand::Local("soa".to_string()),
                        field: "x".to_string(),
                        index: Operand::Const(ConstValue::Usize(0)),
                    },
                },
                Statement::Assign {
                    dst: "mid_y".to_string(),
                    rvalue: Rvalue::FrozenFieldIndexGet {
                        target: Operand::Local("soa".to_string()),
                        field: "y".to_string(),
                        index: Operand::Const(ConstValue::Usize(500_000)),
                    },
                },
                Statement::Assign {
                    dst: "last_z".to_string(),
                    rvalue: Rvalue::FrozenFieldIndexGet {
                        target: Operand::Local("soa".to_string()),
                        field: "z".to_string(),
                        index: Operand::Const(ConstValue::Usize(N - 1)),
                    },
                },
                // Store into local fixed-size array and reduce via ArrayGet inside ForRange
                Statement::ArraySet {
                    dst_array: "samples".to_string(),
                    index: Operand::Const(ConstValue::Usize(0)),
                    value: Operand::Local("first_x".to_string()),
                },
                Statement::ArraySet {
                    dst_array: "samples".to_string(),
                    index: Operand::Const(ConstValue::Usize(1)),
                    value: Operand::Local("mid_y".to_string()),
                },
                Statement::ArraySet {
                    dst_array: "samples".to_string(),
                    index: Operand::Const(ConstValue::Usize(2)),
                    value: Operand::Local("last_z".to_string()),
                },
                Statement::Assign {
                    dst: "s0".to_string(),
                    rvalue: Rvalue::ArrayGet {
                        array: Operand::Local("samples".to_string()),
                        index: Operand::Const(ConstValue::Usize(0)),
                    },
                },
                Statement::Assign {
                    dst: "s1".to_string(),
                    rvalue: Rvalue::ArrayGet {
                        array: Operand::Local("samples".to_string()),
                        index: Operand::Const(ConstValue::Usize(1)),
                    },
                },
                Statement::Assign {
                    dst: "s2".to_string(),
                    rvalue: Rvalue::ArrayGet {
                        array: Operand::Local("samples".to_string()),
                        index: Operand::Const(ConstValue::Usize(2)),
                    },
                },
                Statement::Assign {
                    dst: "sum_samples".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::F32(0.0))),
                },
                Statement::ForRange {
                    var: "k".to_string(),
                    start: Operand::Const(ConstValue::Usize(0)),
                    end: Operand::Const(ConstValue::Usize(3)),
                    body: vec![
                        Statement::Assign {
                            dst: "elem".to_string(),
                            rvalue: Rvalue::ArrayGet {
                                array: Operand::Local("samples".to_string()),
                                index: Operand::Local("k".to_string()),
                            },
                        },
                        Statement::Assign {
                            dst: "sum_samples".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Local("sum_samples".to_string()),
                                rhs: Operand::Local("elem".to_string()),
                            },
                        },
                    ],
                },
                Statement::PrintLine {
                    label: "first_x".to_string(),
                    value: Operand::Local("s0".to_string()),
                    ty: MirType::F32,
                },
                Statement::PrintLine {
                    label: "mid_y".to_string(),
                    value: Operand::Local("s1".to_string()),
                    ty: MirType::F32,
                },
                Statement::PrintLine {
                    label: "last_z".to_string(),
                    value: Operand::Local("s2".to_string()),
                    ty: MirType::F32,
                },
                Statement::PrintLine {
                    label: "sum_samples".to_string(),
                    value: Operand::Local("sum_samples".to_string()),
                    ty: MirType::F32,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23 for 1M-particle SoA");

    // Verify 64-byte aligned heap allocation, zero-init, restrict pointer, vectorization,
    // direct pointer forwarding, -> field indexing, and automatic free before return.
    assert!(
        unit.source_code
            .contains("aligned_alloc(64, ((sizeof(fermix_frozen_ParticleSoA) + 63) / 64) * 64)"),
        "expected 64-byte aligned_alloc for ParticleSoA:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code
            .contains("memset(soa, 0, sizeof(fermix_frozen_ParticleSoA));"),
        "expected memset zero-initialization for non-uninit heap_aligned local:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code
            .contains("fermix_frozen_ParticleSoA * FMX_RESTRICT soa"),
        "expected `*restrict` inout parameter on step_particles:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("FERMIX_LOOP_VECTORIZE"),
        "expected FERMIX_LOOP_VECTORIZE on SoA physics ForRange loop:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("soa->x[(size_t)(i)]"),
        "expected `->` array-field indexing on pointer-backed SoA struct:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code
            .contains("fermix_local_step_particles(soa,"),
        "expected direct pointer forwarding of heap_aligned local to inout param:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("free(soa);"),
        "expected automatic free(soa); before return:\n{}",
        unit.source_code
    );

    let exe_path = dir.join("fermix_soa_million_particles");
    let mut compile_opts = CompileOptions::executable(&exe_path);
    compile_opts.opt_level = 3;
    compile_opts.native_cpu = true;
    compile_opts.lto = true;

    let artifact = backend
        .compile_artifact(&unit, &compile_opts)
        .expect("compile 1M-particle SoA executable with -O3 -march=native -flto");

    let output = Command::new(&artifact.path)
        .output()
        .expect("run 1M-particle SoA executable");
    assert!(
        output.status.success(),
        "1M-particle SoA executable failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    // x = 1.0 + 4 * (0.5 * 0.5) = 2.0
    // y = 2.0 + 4 * (-0.25 * 0.5) = 1.5
    // z = 3.0 + 4 * (1.5 * 0.5) = 6.0
    // sum_samples = 2.0 + 1.5 + 6.0 = 9.5
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "first_x=2.000000\nmid_y=1.500000\nlast_z=6.000000\nsum_samples=9.500000\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// E2E Test: `extern "C"` call into standard C library `libm` (`hypot(3.0, 4.0) == 5.0`)
/// using `CompileOptions::link_libs`.
#[test]
fn e2e_extern_c_libm_hypot() {
    let dir = fresh_temp_dir("ffi_libm");
    let mut module = MirModule::new("ffi_math", AbiVersion::V1_0);

    module.extern_fns.push(MirExternFn {
        name: "hypot".to_string(),
        params: vec![
            MirParam::new("x", MirType::F64),
            MirParam::new("y", MirType::F64),
        ],
        ret_ty: MirType::F64,
    });

    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![MirLocal::new("h", MirType::F64)],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "h".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::ExternC("hypot".to_string()),
                        args: vec![
                            Operand::Const(ConstValue::F64(3.0)),
                            Operand::Const(ConstValue::F64(4.0)),
                        ],
                    },
                },
                Statement::PrintLine {
                    label: "hypot".to_string(),
                    value: Operand::Local("h".to_string()),
                    ty: MirType::F64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23");
    assert!(
        unit.source_code
            .contains("extern double hypot(double x, double y);"),
        "missing extern C prototype in:\n{}",
        unit.source_code
    );

    let exe_path = dir.join("ffi_hypot_app");
    let mut opts = CompileOptions::executable(&exe_path);
    opts.link_libs.push("m".to_string());

    let artifact = backend
        .compile_artifact(&unit, &opts)
        .expect("compile with -lm");
    let output = Command::new(&artifact.path)
        .output()
        .expect("run ffi_hypot_app");
    assert!(
        output.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "hypot=5.000000\n");

    let _ = fs::remove_dir_all(&dir);
}

/// E2E Test: `export "C"` emits an unmangled C ABI symbol in a `.so` that a plain C
/// caller can link and invoke directly.
#[test]
fn e2e_export_c_shared_library_and_c_caller() {
    let dir = fresh_temp_dir("ffi_export_c");
    let mut module = MirModule::new("fermix_clib", AbiVersion::V1_0);

    // export "C" fn fermix_add_mul(a: i64, b: i64, c: i64) -> i64 { return (a + b) * c; }
    module.functions.push(MirFunction {
        name: "fermix_add_mul".to_string(),
        linkage: Linkage::Exported,
        export_c: true,
        params: vec![
            MirParam::new("a", MirType::I64),
            MirParam::new("b", MirType::I64),
            MirParam::new("c", MirType::I64),
        ],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("sum", MirType::I64),
            MirLocal::new("prod", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "sum".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("a".to_string()),
                        rhs: Operand::Local("b".to_string()),
                    },
                },
                Statement::Assign {
                    dst: "prod".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Mul,
                        lhs: Operand::Local("sum".to_string()),
                        rhs: Operand::Local("c".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("prod".to_string()))),
        }],
    });

    let backend = C23Backend::new();
    let so_path = dir.join("libfermix_clib.so");
    let artifact = backend
        .compile_module(
            &module,
            &CodegenOptions::default(),
            &CompileOptions::shared_library(&so_path),
        )
        .expect("compile export C shared library");

    assert!(
        artifact
            .exported_symbols
            .contains(&"fermix_add_mul".to_string()),
        "expected unmangled `fermix_add_mul` in {:?}",
        artifact.exported_symbols
    );

    // Build a plain C caller linking against libfermix_clib.so
    let c_caller = dir.join("caller.c");
    let caller_exe = dir.join("caller_app");
    fs::write(
        &c_caller,
        r#"#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>

extern int64_t fermix_add_mul(int64_t a, int64_t b, int64_t c);

int main(void) {
    int64_t r = fermix_add_mul(3, 4, 6);
    printf("res=%" PRId64 "\n", r);
    return 0;
}
"#,
    )
    .expect("write caller.c");

    let (compiler, std_flag) = C23Backend::detect_compiler(None).expect("detect C compiler");
    let cc_out = Command::new(&compiler)
        .arg(&std_flag)
        .arg(&c_caller)
        .arg("-o")
        .arg(&caller_exe)
        .arg(format!("-L{}", dir.display()))
        .arg(format!("-Wl,-rpath,{}", dir.display()))
        .arg("-lfermix_clib")
        .output()
        .expect("compile C caller");
    assert!(
        cc_out.status.success(),
        "C caller compile failed: {}",
        String::from_utf8_lossy(&cc_out.stderr)
    );

    let run_out = Command::new(&caller_exe).output().expect("run C caller");
    assert!(
        run_out.status.success(),
        "C caller run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout), "res=42\n");

    let _ = fs::remove_dir_all(&dir);
}

/// E2E Test: `extern "C"` calling a custom C `.so` with `inout` (`*restrict`) parameters
/// via `CompileOptions::link_search` and `CompileOptions::link_libs`.
#[test]
fn e2e_extern_c_custom_shared_lib_with_inout() {
    let dir = fresh_temp_dir("ffi_custom_so");
    let c_lib_src = dir.join("cswap.c");
    let c_lib_so = dir.join("libcswap.so");
    fs::write(
        &c_lib_src,
        r#"#include <stdint.h>

void c_swap_i64(int64_t *restrict a, int64_t *restrict b) {
    int64_t tmp = *a;
    *a = *b;
    *b = tmp;
}
"#,
    )
    .expect("write cswap.c");

    let (compiler, std_flag) = C23Backend::detect_compiler(None).expect("detect C compiler");
    let cc_out = Command::new(&compiler)
        .args([&std_flag, "-fPIC", "-shared"])
        .arg(&c_lib_src)
        .arg("-o")
        .arg(&c_lib_so)
        .output()
        .expect("compile libcswap.so");
    assert!(
        cc_out.status.success(),
        "libcswap.so compile failed: {}",
        String::from_utf8_lossy(&cc_out.stderr)
    );

    let mut module = MirModule::new("ffi_swap_app", AbiVersion::V1_0);
    module.extern_fns.push(MirExternFn {
        name: "c_swap_i64".to_string(),
        params: vec![
            MirParam::inout("a", MirType::I64),
            MirParam::inout("b", MirType::I64),
        ],
        ret_ty: MirType::Unit,
    });
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("x", MirType::I64),
            MirLocal::new("y", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "x".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(10))),
                },
                Statement::Assign {
                    dst: "y".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(25))),
                },
                Statement::CallVoid {
                    target: CallTarget::ExternC("c_swap_i64".to_string()),
                    args: vec![
                        Operand::Local("x".to_string()),
                        Operand::Local("y".to_string()),
                    ],
                },
                Statement::PrintLine {
                    label: "x".to_string(),
                    value: Operand::Local("x".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "y".to_string(),
                    value: Operand::Local("y".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let exe_path = dir.join("ffi_swap_exe");
    let mut opts = CompileOptions::executable(&exe_path);
    opts.link_search.push(dir.clone());
    opts.link_libs.push("cswap".to_string());

    let artifact = backend
        .compile_module(&module, &CodegenOptions::default(), &opts)
        .expect("compile ffi_swap_exe");
    let run_out = Command::new(&artifact.path)
        .output()
        .expect("run ffi_swap_exe");
    assert!(
        run_out.status.success(),
        "ffi_swap_exe failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout), "x=25\ny=10\n");

    let _ = fs::remove_dir_all(&dir);
}

fn preferred_gcc15_compile_opts(output_path: PathBuf) -> CompileOptions {
    CompileOptions::executable(output_path)
}

fn run_compiled_binary(bin: &std::path::Path) -> std::process::Output {
    Command::new(bin).output().expect("execute compiled binary")
}

/// E2E Test 10: Tagged `enum` + `SwitchTag` match dispatch with variant payloads under GCC 15 C23.
#[test]
fn e2e_c23_tagged_enum_match_with_payloads() {
    use fermix_codegen::{MirEnumDef, MirEnumVariant};

    let dir = fresh_temp_dir("enum_match");
    let mut module = MirModule::new("app::shapes", AbiVersion::V1_0);

    module.enums.push(MirEnumDef {
        name: "Shape".to_string(),
        variants: vec![
            MirEnumVariant {
                name: "Point".to_string(),
                tag: 0,
                payload: vec![],
            },
            MirEnumVariant {
                name: "Circle".to_string(),
                tag: 1,
                payload: vec![("r".to_string(), MirType::I64)],
            },
            MirEnumVariant {
                name: "Rect".to_string(),
                tag: 2,
                payload: vec![
                    ("w".to_string(), MirType::I64),
                    ("h".to_string(), MirType::I64),
                ],
            },
        ],
    });

    // fn shape_score(s: Shape) -> i64
    // Point => 0, Circle(r) => 3 * r * r, Rect(w, h) => w * h
    module.functions.push(MirFunction {
        name: "shape_score".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam::new("s", MirType::Enum("Shape".to_string()))],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("r", MirType::I64),
            MirLocal::new("rr", MirType::I64),
            MirLocal::new("w", MirType::I64),
            MirLocal::new("h", MirType::I64),
            MirLocal::new("res", MirType::I64),
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![],
                terminator: Terminator::SwitchTag {
                    scrutinee: Operand::Local("s".to_string()),
                    cases: vec![
                        (0, "arm_point".to_string()),
                        (1, "arm_circle".to_string()),
                        (2, "arm_rect".to_string()),
                    ],
                    default_bb: "arm_trap".to_string(),
                },
            },
            BasicBlock {
                label: "arm_point".to_string(),
                statements: vec![],
                terminator: Terminator::Return(Some(Operand::Const(ConstValue::I64(0)))),
            },
            BasicBlock {
                label: "arm_circle".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "r".to_string(),
                        rvalue: Rvalue::EnumPayload {
                            scrutinee: Operand::Local("s".to_string()),
                            variant: "Circle".to_string(),
                            field: "r".to_string(),
                        },
                    },
                    Statement::Assign {
                        dst: "rr".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Local("r".to_string()),
                            rhs: Operand::Local("r".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "res".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Const(ConstValue::I64(3)),
                            rhs: Operand::Local("rr".to_string()),
                        },
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Local("res".to_string()))),
            },
            BasicBlock {
                label: "arm_rect".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "w".to_string(),
                        rvalue: Rvalue::EnumPayload {
                            scrutinee: Operand::Local("s".to_string()),
                            variant: "Rect".to_string(),
                            field: "w".to_string(),
                        },
                    },
                    Statement::Assign {
                        dst: "h".to_string(),
                        rvalue: Rvalue::EnumPayload {
                            scrutinee: Operand::Local("s".to_string()),
                            variant: "Rect".to_string(),
                            field: "h".to_string(),
                        },
                    },
                    Statement::Assign {
                        dst: "res".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Local("w".to_string()),
                            rhs: Operand::Local("h".to_string()),
                        },
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Local("res".to_string()))),
            },
            BasicBlock {
                label: "arm_trap".to_string(),
                statements: vec![],
                terminator: Terminator::Trap("invalid Shape tag".to_string()),
            },
        ],
    });

    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("p", MirType::Enum("Shape".to_string())),
            MirLocal::new("c", MirType::Enum("Shape".to_string())),
            MirLocal::new("r", MirType::Enum("Shape".to_string())),
            MirLocal::new("sp", MirType::I64),
            MirLocal::new("sc", MirType::I64),
            MirLocal::new("sr", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "p".to_string(),
                    rvalue: Rvalue::EnumConstruct {
                        enum_name: "Shape".to_string(),
                        variant: "Point".to_string(),
                        tag: 0,
                        payload: vec![],
                    },
                },
                Statement::Assign {
                    dst: "c".to_string(),
                    rvalue: Rvalue::EnumConstruct {
                        enum_name: "Shape".to_string(),
                        variant: "Circle".to_string(),
                        tag: 1,
                        payload: vec![("r".to_string(), Operand::Const(ConstValue::I64(5)))],
                    },
                },
                Statement::Assign {
                    dst: "r".to_string(),
                    rvalue: Rvalue::EnumConstruct {
                        enum_name: "Shape".to_string(),
                        variant: "Rect".to_string(),
                        tag: 2,
                        payload: vec![
                            ("w".to_string(), Operand::Const(ConstValue::I64(4))),
                            ("h".to_string(), Operand::Const(ConstValue::I64(6))),
                        ],
                    },
                },
                Statement::Assign {
                    dst: "sp".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("shape_score".to_string()),
                        args: vec![Operand::Local("p".to_string())],
                    },
                },
                Statement::Assign {
                    dst: "sc".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("shape_score".to_string()),
                        args: vec![Operand::Local("c".to_string())],
                    },
                },
                Statement::Assign {
                    dst: "sr".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("shape_score".to_string()),
                        args: vec![Operand::Local("r".to_string())],
                    },
                },
                Statement::PrintLine {
                    label: "point".to_string(),
                    value: Operand::Local("sp".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "circle".to_string(),
                    value: Operand::Local("sc".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "rect".to_string(),
                    value: Operand::Local("sr".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let bin_path = dir.join("enum_match_bin");
    let artifact = backend
        .compile_module(
            &module,
            &CodegenOptions::default(),
            &preferred_gcc15_compile_opts(bin_path),
        )
        .expect("compile tagged enum + match C23 binary");

    let out = run_compiled_binary(&artifact.path);
    assert!(out.status.success(), "binary failed: {:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout, "point=0\ncircle=75\nrect=24\n");
}

/// E2E Test 11: End-to-end `! Err` (`ok` / `fail` / `?` propagation / `catch` recovery) under GCC 15 C23.
#[test]
fn e2e_c23_result_try_propagation_and_catch_recovery() {
    let dir = fresh_temp_dir("result_try_catch");
    let mut module = MirModule::new("app::fallible", AbiVersion::V1_0);
    let res_ty = MirType::result(MirType::I64, MirType::U32);

    // fn checked_div(a: i64, b: i64) -> i64 ! u32
    module.functions.push(MirFunction {
        name: "checked_div".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::new("a", MirType::I64),
            MirParam::new("b", MirType::I64),
        ],
        ret_ty: res_ty.clone(),
        locals: vec![
            MirLocal::new("is_zero", MirType::Bool),
            MirLocal::new("q", MirType::I64),
            MirLocal::new("ret", res_ty.clone()),
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![Statement::Assign {
                    dst: "is_zero".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Eq,
                        lhs: Operand::Local("b".to_string()),
                        rhs: Operand::Const(ConstValue::I64(0)),
                    },
                }],
                terminator: Terminator::Branch {
                    cond: Operand::Local("is_zero".to_string()),
                    then_bb: "fail_bb".to_string(),
                    else_bb: "ok_bb".to_string(),
                },
            },
            BasicBlock {
                label: "fail_bb".to_string(),
                statements: vec![Statement::Assign {
                    dst: "ret".to_string(),
                    rvalue: Rvalue::ResultErr {
                        ok_ty: MirType::I64,
                        err_ty: MirType::U32,
                        value: Operand::Const(ConstValue::U32(404)),
                    },
                }],
                terminator: Terminator::Return(Some(Operand::Local("ret".to_string()))),
            },
            BasicBlock {
                label: "ok_bb".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "q".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Div,
                            lhs: Operand::Local("a".to_string()),
                            rhs: Operand::Local("b".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "ret".to_string(),
                        rvalue: Rvalue::ResultOk {
                            ok_ty: MirType::I64,
                            err_ty: MirType::U32,
                            value: Operand::Local("q".to_string()),
                        },
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Local("ret".to_string()))),
            },
        ],
    });

    // fn div_then_add(a: i64, b: i64, delta: i64) -> i64 ! u32 {
    //     let q = checked_div(a, b)?;
    //     return ok(q + delta);
    // }
    module.functions.push(MirFunction {
        name: "div_then_add".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::new("a", MirType::I64),
            MirParam::new("b", MirType::I64),
            MirParam::new("delta", MirType::I64),
        ],
        ret_ty: res_ty.clone(),
        locals: vec![
            MirLocal::new("raw", res_ty.clone()),
            MirLocal::new("is_ok", MirType::Bool),
            MirLocal::new("err_code", MirType::U32),
            MirLocal::new("q", MirType::I64),
            MirLocal::new("sum", MirType::I64),
            MirLocal::new("out", res_ty.clone()),
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "raw".to_string(),
                        rvalue: Rvalue::Call {
                            target: CallTarget::Local("checked_div".to_string()),
                            args: vec![
                                Operand::Local("a".to_string()),
                                Operand::Local("b".to_string()),
                            ],
                        },
                    },
                    Statement::Assign {
                        dst: "is_ok".to_string(),
                        rvalue: Rvalue::ResultIsOk(Operand::Local("raw".to_string())),
                    },
                ],
                terminator: Terminator::Branch {
                    cond: Operand::Local("is_ok".to_string()),
                    then_bb: "try_ok".to_string(),
                    else_bb: "try_propagate".to_string(),
                },
            },
            BasicBlock {
                label: "try_propagate".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "err_code".to_string(),
                        rvalue: Rvalue::ResultUnwrapErr(Operand::Local("raw".to_string())),
                    },
                    Statement::Assign {
                        dst: "out".to_string(),
                        rvalue: Rvalue::ResultErr {
                            ok_ty: MirType::I64,
                            err_ty: MirType::U32,
                            value: Operand::Local("err_code".to_string()),
                        },
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Local("out".to_string()))),
            },
            BasicBlock {
                label: "try_ok".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "q".to_string(),
                        rvalue: Rvalue::ResultUnwrapOk(Operand::Local("raw".to_string())),
                    },
                    Statement::Assign {
                        dst: "sum".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("q".to_string()),
                            rhs: Operand::Local("delta".to_string()),
                        },
                    },
                    Statement::Assign {
                        dst: "out".to_string(),
                        rvalue: Rvalue::ResultOk {
                            ok_ty: MirType::I64,
                            err_ty: MirType::U32,
                            value: Operand::Local("sum".to_string()),
                        },
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Local("out".to_string()))),
            },
        ],
    });

    // main: tests both ok path and catch recovery path
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("r1", res_ty.clone()),
            MirLocal::new("v1", MirType::I64),
            MirLocal::new("r2", res_ty),
            MirLocal::new("r2_ok", MirType::Bool),
            MirLocal::new("e2", MirType::U32),
            MirLocal::new("recovered", MirType::I64),
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "r1".to_string(),
                        rvalue: Rvalue::Call {
                            target: CallTarget::Local("div_then_add".to_string()),
                            args: vec![
                                Operand::Const(ConstValue::I64(100)),
                                Operand::Const(ConstValue::I64(4)),
                                Operand::Const(ConstValue::I64(7)),
                            ],
                        },
                    },
                    Statement::Assign {
                        dst: "v1".to_string(),
                        rvalue: Rvalue::ResultUnwrapOk(Operand::Local("r1".to_string())),
                    },
                    Statement::PrintLine {
                        label: "ok_val".to_string(),
                        value: Operand::Local("v1".to_string()),
                        ty: MirType::I64,
                    },
                    Statement::Assign {
                        dst: "r2".to_string(),
                        rvalue: Rvalue::Call {
                            target: CallTarget::Local("div_then_add".to_string()),
                            args: vec![
                                Operand::Const(ConstValue::I64(100)),
                                Operand::Const(ConstValue::I64(0)),
                                Operand::Const(ConstValue::I64(7)),
                            ],
                        },
                    },
                    Statement::Assign {
                        dst: "r2_ok".to_string(),
                        rvalue: Rvalue::ResultIsOk(Operand::Local("r2".to_string())),
                    },
                ],
                terminator: Terminator::Branch {
                    cond: Operand::Local("r2_ok".to_string()),
                    then_bb: "r2_was_ok".to_string(),
                    else_bb: "r2_catch".to_string(),
                },
            },
            BasicBlock {
                label: "r2_was_ok".to_string(),
                statements: vec![Statement::Assign {
                    dst: "recovered".to_string(),
                    rvalue: Rvalue::ResultUnwrapOk(Operand::Local("r2".to_string())),
                }],
                terminator: Terminator::Goto("done".to_string()),
            },
            BasicBlock {
                label: "r2_catch".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "e2".to_string(),
                        rvalue: Rvalue::ResultUnwrapErr(Operand::Local("r2".to_string())),
                    },
                    Statement::Assign {
                        dst: "recovered".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("e2".to_string()),
                            rhs: Operand::Const(ConstValue::I64(1000)),
                        },
                    },
                ],
                terminator: Terminator::Goto("done".to_string()),
            },
            BasicBlock {
                label: "done".to_string(),
                statements: vec![Statement::PrintLine {
                    label: "caught".to_string(),
                    value: Operand::Local("recovered".to_string()),
                    ty: MirType::I64,
                }],
                terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
            },
        ],
    });

    let backend = C23Backend::new();
    let bin_path = dir.join("result_try_catch_bin");
    let artifact = backend
        .compile_module(
            &module,
            &CodegenOptions::default(),
            &preferred_gcc15_compile_opts(bin_path),
        )
        .expect("compile Result try/catch C23 binary");

    let out = run_compiled_binary(&artifact.path);
    assert!(out.status.success(), "binary failed: {:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout, "ok_val=32\ncaught=1404\n");
}

/// E2E Test 12: Interface Witness Table dynamic dispatch across 2 concrete structs under GCC 15 C23.
#[test]
fn e2e_c23_interface_witness_dynamic_dispatch() {
    use fermix_codegen::{MirInterfaceDef, MirInterfaceMethod, MirWitnessTable};

    let dir = fresh_temp_dir("witness_dispatch");
    let mut module = MirModule::new("app::witness", AbiVersion::V1_0);

    // Two concrete frozen structs: Square { side: i64 } and Rect { w: i64, h: i64 }
    module.frozen_structs.push(StructDef {
        module: "app::witness".to_string(),
        name: "Square".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![FieldDef::public(
            "side",
            AbiType::Primitive(PrimitiveType::I64),
        )],
    });
    module.frozen_structs.push(StructDef {
        module: "app::witness".to_string(),
        name: "Rect".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("w", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::public("h", AbiType::Primitive(PrimitiveType::I64)),
        ],
    });

    // interface Measurable { fn area(self) -> i64; fn scaled(self, k: i64) -> i64; }
    module.interfaces.push(MirInterfaceDef {
        name: "Measurable".to_string(),
        methods: vec![
            MirInterfaceMethod {
                name: "area".to_string(),
                params: vec![],
                ret_ty: MirType::I64,
            },
            MirInterfaceMethod {
                name: "scaled".to_string(),
                params: vec![MirType::I64],
                ret_ty: MirType::I64,
            },
        ],
    });

    // Witness tables for Square and Rect
    module.witness_tables.push(MirWitnessTable {
        interface_name: "Measurable".to_string(),
        concrete_type: "Square".to_string(),
        method_impls: vec![
            ("area".to_string(), "square_area".to_string()),
            ("scaled".to_string(), "square_scaled".to_string()),
        ],
    });
    module.witness_tables.push(MirWitnessTable {
        interface_name: "Measurable".to_string(),
        concrete_type: "Rect".to_string(),
        method_impls: vec![
            ("area".to_string(), "rect_area".to_string()),
            ("scaled".to_string(), "rect_scaled".to_string()),
        ],
    });

    // Square methods
    module.functions.push(MirFunction {
        name: "square_area".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam::new("self_ptr", MirType::Ptr)],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("s", MirType::I64),
            MirLocal::new("a", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "s".to_string(),
                    rvalue: Rvalue::PtrDerefFrozenField {
                        ptr: Operand::Local("self_ptr".to_string()),
                        struct_name: "Square".to_string(),
                        field: "side".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Mul,
                        lhs: Operand::Local("s".to_string()),
                        rhs: Operand::Local("s".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("a".to_string()))),
        }],
    });
    module.functions.push(MirFunction {
        name: "square_scaled".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::new("self_ptr", MirType::Ptr),
            MirParam::new("k", MirType::I64),
        ],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("a", MirType::I64),
            MirLocal::new("res", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("square_area".to_string()),
                        args: vec![Operand::Local("self_ptr".to_string())],
                    },
                },
                Statement::Assign {
                    dst: "res".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Mul,
                        lhs: Operand::Local("a".to_string()),
                        rhs: Operand::Local("k".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("res".to_string()))),
        }],
    });

    // Rect methods
    module.functions.push(MirFunction {
        name: "rect_area".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam::new("self_ptr", MirType::Ptr)],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("w", MirType::I64),
            MirLocal::new("h", MirType::I64),
            MirLocal::new("a", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "w".to_string(),
                    rvalue: Rvalue::PtrDerefFrozenField {
                        ptr: Operand::Local("self_ptr".to_string()),
                        struct_name: "Rect".to_string(),
                        field: "w".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "h".to_string(),
                    rvalue: Rvalue::PtrDerefFrozenField {
                        ptr: Operand::Local("self_ptr".to_string()),
                        struct_name: "Rect".to_string(),
                        field: "h".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Mul,
                        lhs: Operand::Local("w".to_string()),
                        rhs: Operand::Local("h".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("a".to_string()))),
        }],
    });
    module.functions.push(MirFunction {
        name: "rect_scaled".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::new("self_ptr", MirType::Ptr),
            MirParam::new("k", MirType::I64),
        ],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("a", MirType::I64),
            MirLocal::new("res", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("rect_area".to_string()),
                        args: vec![Operand::Local("self_ptr".to_string())],
                    },
                },
                Statement::Assign {
                    dst: "res".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Mul,
                        lhs: Operand::Local("a".to_string()),
                        rhs: Operand::Local("k".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("res".to_string()))),
        }],
    });

    // Dynamic dispatch consumer: eval_dyn(obj: dyn Measurable, k: i64) -> i64
    module.functions.push(MirFunction {
        name: "eval_dyn".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam::new("obj", MirType::DynInterface("Measurable".to_string())),
            MirParam::new("k", MirType::I64),
        ],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("a", MirType::I64),
            MirLocal::new("s", MirType::I64),
            MirLocal::new("total", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::DynCall {
                        receiver: Operand::Local("obj".to_string()),
                        interface_name: "Measurable".to_string(),
                        method: "area".to_string(),
                        args: vec![],
                    },
                },
                Statement::Assign {
                    dst: "s".to_string(),
                    rvalue: Rvalue::DynCall {
                        receiver: Operand::Local("obj".to_string()),
                        interface_name: "Measurable".to_string(),
                        method: "scaled".to_string(),
                        args: vec![Operand::Local("k".to_string())],
                    },
                },
                Statement::Assign {
                    dst: "total".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("a".to_string()),
                        rhs: Operand::Local("s".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("total".to_string()))),
        }],
    });

    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("sq", MirType::FrozenStruct("Square".to_string())),
            MirLocal::new("rc", MirType::FrozenStruct("Rect".to_string())),
            MirLocal::new("d_sq", MirType::DynInterface("Measurable".to_string())),
            MirLocal::new("d_rc", MirType::DynInterface("Measurable".to_string())),
            MirLocal::new("v_sq", MirType::I64),
            MirLocal::new("v_rc", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "sq".to_string(),
                    rvalue: Rvalue::FrozenStructInit {
                        struct_name: "Square".to_string(),
                        fields: vec![("side".to_string(), Operand::Const(ConstValue::I64(6)))],
                    },
                },
                Statement::Assign {
                    dst: "rc".to_string(),
                    rvalue: Rvalue::FrozenStructInit {
                        struct_name: "Rect".to_string(),
                        fields: vec![
                            ("w".to_string(), Operand::Const(ConstValue::I64(4))),
                            ("h".to_string(), Operand::Const(ConstValue::I64(9))),
                        ],
                    },
                },
                Statement::Assign {
                    dst: "d_sq".to_string(),
                    rvalue: Rvalue::MakeDynObject {
                        interface_name: "Measurable".to_string(),
                        concrete_type: "Square".to_string(),
                        data_local: "sq".to_string(),
                    },
                },
                Statement::Assign {
                    dst: "d_rc".to_string(),
                    rvalue: Rvalue::MakeDynObject {
                        interface_name: "Measurable".to_string(),
                        concrete_type: "Rect".to_string(),
                        data_local: "rc".to_string(),
                    },
                },
                // Square(6): area=36, scaled(2)=72, total=108
                Statement::Assign {
                    dst: "v_sq".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("eval_dyn".to_string()),
                        args: vec![
                            Operand::Local("d_sq".to_string()),
                            Operand::Const(ConstValue::I64(2)),
                        ],
                    },
                },
                // Rect(4,9): area=36, scaled(3)=108, total=144
                Statement::Assign {
                    dst: "v_rc".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("eval_dyn".to_string()),
                        args: vec![
                            Operand::Local("d_rc".to_string()),
                            Operand::Const(ConstValue::I64(3)),
                        ],
                    },
                },
                Statement::PrintLine {
                    label: "sq".to_string(),
                    value: Operand::Local("v_sq".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "rc".to_string(),
                    value: Operand::Local("v_rc".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let bin_path = dir.join("witness_dispatch_bin");
    let artifact = backend
        .compile_module(
            &module,
            &CodegenOptions::default(),
            &preferred_gcc15_compile_opts(bin_path),
        )
        .expect("compile witness dispatch C23 binary");

    let out = run_compiled_binary(&artifact.path);
    assert!(out.status.success(), "binary failed: {:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout, "sq=108\nrc=144\n");
}

/// E2E Test 13: Built-in `test_harness` C23 `main()` runner executing `is_test` functions.
#[test]
fn e2e_c23_builtin_test_harness_runner() {
    let dir = fresh_temp_dir("test_harness");
    let mut module = MirModule::new("app::tests", AbiVersion::V1_0);

    // User main exists too, verifying `test_harness: true` shadows it cleanly without collision.
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    // Test 1: passing arithmetic test
    let t1 = MirFunction::new_test(
        "test_add_exact",
        vec![
            MirLocal::new("sum", MirType::I64),
            MirLocal::new("ok", MirType::Bool),
        ],
        vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "sum".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Const(ConstValue::I64(20)),
                        rhs: Operand::Const(ConstValue::I64(22)),
                    },
                },
                Statement::Assign {
                    dst: "ok".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Eq,
                        lhs: Operand::Local("sum".to_string()),
                        rhs: Operand::Const(ConstValue::I64(42)),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("ok".to_string()))),
        }],
    );
    assert!(t1.is_test());
    module.functions.push(t1);

    // Test 2: passing multiplication test
    let t2 = MirFunction::new_test(
        "test_mul_exact",
        vec![
            MirLocal::new("prod", MirType::I64),
            MirLocal::new("ok", MirType::Bool),
        ],
        vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "prod".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Mul,
                        lhs: Operand::Const(ConstValue::I64(6)),
                        rhs: Operand::Const(ConstValue::I64(7)),
                    },
                },
                Statement::Assign {
                    dst: "ok".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Eq,
                        lhs: Operand::Local("prod".to_string()),
                        rhs: Operand::Const(ConstValue::I64(42)),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("ok".to_string()))),
        }],
    );
    module.functions.push(t2);

    let backend = C23Backend::new();
    let harness_opts = CodegenOptions {
        test_harness: true,
        ..CodegenOptions::default()
    };

    // 1. All-passing harness run -> exit code 0.
    let pass_bin = dir.join("harness_pass_bin");
    let pass_artifact = backend
        .compile_module(
            &module,
            &harness_opts,
            &preferred_gcc15_compile_opts(pass_bin),
        )
        .expect("compile all-passing test harness");
    let pass_out = run_compiled_binary(&pass_artifact.path);
    assert!(pass_out.status.success(), "expected exit 0: {:?}", pass_out);
    let pass_stdout = String::from_utf8_lossy(&pass_out.stdout);
    assert_eq!(
        pass_stdout,
        "[PASS] test_add_exact\n[PASS] test_mul_exact\ntest result: 2/2 passed, 0 failed\n"
    );

    // 2. Add a failing test -> non-zero exit code (1) and exact [FAIL] report.
    let t3 = MirFunction::new_test(
        "test_expected_fail",
        vec![],
        vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::Bool(false)))),
        }],
    );
    module.functions.push(t3);

    let fail_bin = dir.join("harness_fail_bin");
    let fail_artifact = backend
        .compile_module(
            &module,
            &harness_opts,
            &preferred_gcc15_compile_opts(fail_bin),
        )
        .expect("compile mixed pass/fail test harness");
    let fail_out = run_compiled_binary(&fail_artifact.path);
    assert_eq!(
        fail_out.status.code(),
        Some(1),
        "expected exit code 1 when a test fails: {:?}",
        fail_out
    );
    let fail_stdout = String::from_utf8_lossy(&fail_out.stdout);
    assert_eq!(
        fail_stdout,
        "[PASS] test_add_exact\n[PASS] test_mul_exact\n[FAIL] test_expected_fail\ntest result: 2/3 passed, 1 failed\n"
    );
}

#[test]
fn e2e_stage1_str_const_and_loop_break_continue() {
    let dir = fresh_temp_dir("stage1_str_loop");
    let mut module = MirModule::new("app::stage1_demo", AbiVersion::V1_0);

    module.extern_fns.push(MirExternFn {
        name: "strlen".to_string(),
        params: vec![MirParam::new("s", MirType::Str)],
        ret_ty: MirType::I64,
    });

    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("len", MirType::I64),
            MirLocal::new("hits", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "len".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::ExternC("strlen".to_string()),
                        args: vec![Operand::Const(ConstValue::Str("fermix-stage1".to_string()))],
                    },
                },
                Statement::ForRange {
                    var: "i".to_string(),
                    start: Operand::Const(ConstValue::I64(0)),
                    end: Operand::Const(ConstValue::I64(5)),
                    body: vec![
                        Statement::Assign {
                            dst: "hits".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Local("hits".to_string()),
                                rhs: Operand::Const(ConstValue::I64(1)),
                            },
                        },
                        Statement::Break,
                    ],
                },
                Statement::PrintLine {
                    label: "strlen".to_string(),
                    value: Operand::Local("len".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "hits".to_string(),
                    value: Operand::Local("hits".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "tag".to_string(),
                    value: Operand::Const(ConstValue::Str("fermix-stage1".to_string())),
                    ty: MirType::Str,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23 for stage1_demo");

    assert!(
        unit.source_code.contains("break;"),
        "expected `break;` in C23 output:\n{}",
        unit.source_code
    );
    assert!(
        unit.source_code.contains("\"fermix-stage1\""),
        "expected string literal in C23 output:\n{}",
        unit.source_code
    );

    let exe_path = dir.join("stage1_demo");
    let artifact = backend
        .compile_artifact(&unit, &CompileOptions::executable(&exe_path))
        .expect("compile stage1_demo");

    let output = Command::new(&artifact.path)
        .output()
        .expect("run stage1_demo");
    assert!(
        output.status.success(),
        "stage1_demo failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "strlen=13\nhits=1\ntag=fermix-stage1\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn array_lit_repeat_and_fn_addr_c23_e2e() {
    let dir = fresh_temp_dir("array_lit_repeat_fn_addr");

    let mut module = MirModule::new("arr_fn_demo", AbiVersion::V1_0);

    // Two distinct local functions whose addresses we take via Rvalue::FnAddr.
    module.functions.push(MirFunction {
        name: "worker_a".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![],
        ret_ty: MirType::Unit,
        locals: vec![],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![],
            terminator: Terminator::Return(None),
        }],
    });
    module.functions.push(MirFunction {
        name: "worker_b".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![],
        ret_ty: MirType::Unit,
        locals: vec![],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![],
            terminator: Terminator::Return(None),
        }],
    });

    // Callee accepting two function pointers as MirType::Ptr and checking they differ.
    module.functions.push(MirFunction {
        name: "ptrs_differ".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![
            MirParam {
                name: "cb1".to_string(),
                ty: MirType::Ptr,
                is_inout: false,
            },
            MirParam {
                name: "cb2".to_string(),
                ty: MirType::Ptr,
                is_inout: false,
            },
        ],
        ret_ty: MirType::I64,
        locals: vec![MirLocal {
            name: "ok".to_string(),
            ty: MirType::Bool,
            uninit: false,
            heap_aligned: false,
        }],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![Statement::Assign {
                    dst: "ok".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Ne,
                        lhs: Operand::Local("cb1".to_string()),
                        rhs: Operand::Local("cb2".to_string()),
                    },
                }],
                terminator: Terminator::Branch {
                    cond: Operand::Local("ok".to_string()),
                    then_bb: "diff".to_string(),
                    else_bb: "same".to_string(),
                },
            },
            BasicBlock {
                label: "diff".to_string(),
                statements: vec![],
                terminator: Terminator::Return(Some(Operand::Const(ConstValue::I64(1)))),
            },
            BasicBlock {
                label: "same".to_string(),
                statements: vec![],
                terminator: Terminator::Return(Some(Operand::Const(ConstValue::I64(0)))),
            },
        ],
    });

    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal {
                name: "k".to_string(),
                ty: MirType::Array {
                    elem: Box::new(MirType::I64),
                    len: 4,
                },
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "z".to_string(),
                ty: MirType::Array {
                    elem: Box::new(MirType::I64),
                    len: 8,
                },
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "r".to_string(),
                ty: MirType::Array {
                    elem: Box::new(MirType::I64),
                    len: 6,
                },
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "k2".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "z5".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "r4".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "fn_a".to_string(),
                ty: MirType::Ptr,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "fn_b".to_string(),
                ty: MirType::Ptr,
                uninit: false,
                heap_aligned: false,
            },
            MirLocal {
                name: "cb_ok".to_string(),
                ty: MirType::I64,
                uninit: false,
                heap_aligned: false,
            },
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "k".to_string(),
                    rvalue: Rvalue::ArrayLit(vec![
                        Operand::Const(ConstValue::I64(10)),
                        Operand::Const(ConstValue::I64(20)),
                        Operand::Const(ConstValue::I64(30)),
                        Operand::Const(ConstValue::I64(40)),
                    ]),
                },
                Statement::Assign {
                    dst: "z".to_string(),
                    rvalue: Rvalue::ArrayRepeat {
                        value: Operand::Const(ConstValue::I64(0)),
                        len: 8,
                    },
                },
                Statement::Assign {
                    dst: "r".to_string(),
                    rvalue: Rvalue::ArrayRepeat {
                        value: Operand::Const(ConstValue::I64(7)),
                        len: 6,
                    },
                },
                Statement::Assign {
                    dst: "k2".to_string(),
                    rvalue: Rvalue::ArrayGet {
                        array: Operand::Local("k".to_string()),
                        index: Operand::Const(ConstValue::I64(2)),
                    },
                },
                Statement::Assign {
                    dst: "z5".to_string(),
                    rvalue: Rvalue::ArrayGet {
                        array: Operand::Local("z".to_string()),
                        index: Operand::Const(ConstValue::I64(5)),
                    },
                },
                Statement::Assign {
                    dst: "r4".to_string(),
                    rvalue: Rvalue::ArrayGet {
                        array: Operand::Local("r".to_string()),
                        index: Operand::Const(ConstValue::I64(4)),
                    },
                },
                Statement::Assign {
                    dst: "fn_a".to_string(),
                    rvalue: Rvalue::FnAddr("worker_a".to_string()),
                },
                Statement::Assign {
                    dst: "fn_b".to_string(),
                    rvalue: Rvalue::FnAddr("worker_b".to_string()),
                },
                Statement::Assign {
                    dst: "cb_ok".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("ptrs_differ".to_string()),
                        args: vec![
                            Operand::Local("fn_a".to_string()),
                            Operand::Local("fn_b".to_string()),
                        ],
                    },
                },
                Statement::PrintLine {
                    label: "k2".to_string(),
                    value: Operand::Local("k2".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "z5".to_string(),
                    value: Operand::Local("z5".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "r4".to_string(),
                    value: Operand::Local("r4".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "cb_ok".to_string(),
                    value: Operand::Local("cb_ok".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23 for arr_fn_demo");

    let exe_path = dir.join("arr_fn_demo");
    let artifact = backend
        .compile_artifact(&unit, &CompileOptions::executable(&exe_path))
        .expect("compile arr_fn_demo with -Werror");

    let output = Command::new(&artifact.path)
        .output()
        .expect("run arr_fn_demo");
    assert!(
        output.status.success(),
        "arr_fn_demo failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "k2=30
z5=0
r4=7
cb_ok=1
"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_c23_explicit_casts() {
    let dir = fresh_temp_dir("explicit_casts");
    let mut module = MirModule::new("casts_demo", AbiVersion::V1_0);
    module.functions.push(MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("b", MirType::U8),
            MirLocal::new("u", MirType::Usize),
            MirLocal::new("big", MirType::I64),
            MirLocal::new("b_to_i64", MirType::I64),
            MirLocal::new("u_to_i64", MirType::I64),
            MirLocal::new("big_to_u8", MirType::U8),
            MirLocal::new("big_to_u32", MirType::U32),
            MirLocal::new("as_ptr", MirType::Ptr),
            MirLocal::new("roundtrip", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "b".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::U8(200))),
                },
                Statement::Assign {
                    dst: "u".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::Usize(42))),
                },
                Statement::Assign {
                    dst: "big".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(0x1_0000_0123))),
                },
                Statement::Assign {
                    dst: "b_to_i64".to_string(),
                    rvalue: Rvalue::Cast {
                        val: Operand::Local("b".to_string()),
                        target_ty: MirType::I64,
                    },
                },
                Statement::Assign {
                    dst: "u_to_i64".to_string(),
                    rvalue: Rvalue::Cast {
                        val: Operand::Local("u".to_string()),
                        target_ty: MirType::I64,
                    },
                },
                Statement::Assign {
                    dst: "big_to_u8".to_string(),
                    rvalue: Rvalue::Cast {
                        val: Operand::Local("big".to_string()),
                        target_ty: MirType::U8,
                    },
                },
                Statement::Assign {
                    dst: "big_to_u32".to_string(),
                    rvalue: Rvalue::Cast {
                        val: Operand::Local("big".to_string()),
                        target_ty: MirType::U32,
                    },
                },
                Statement::Assign {
                    dst: "as_ptr".to_string(),
                    rvalue: Rvalue::Cast {
                        val: Operand::Local("u_to_i64".to_string()),
                        target_ty: MirType::Ptr,
                    },
                },
                Statement::Assign {
                    dst: "roundtrip".to_string(),
                    rvalue: Rvalue::Cast {
                        val: Operand::Local("as_ptr".to_string()),
                        target_ty: MirType::I64,
                    },
                },
                Statement::PrintLine {
                    label: "b_to_i64".to_string(),
                    value: Operand::Local("b_to_i64".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "u_to_i64".to_string(),
                    value: Operand::Local("u_to_i64".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "big_to_u8".to_string(),
                    value: Operand::Local("big_to_u8".to_string()),
                    ty: MirType::U8,
                },
                Statement::PrintLine {
                    label: "big_to_u32".to_string(),
                    value: Operand::Local("big_to_u32".to_string()),
                    ty: MirType::U32,
                },
                Statement::PrintLine {
                    label: "roundtrip".to_string(),
                    value: Operand::Local("roundtrip".to_string()),
                    ty: MirType::I64,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&module, &CodegenOptions::default())
        .expect("emit C23 for casts_demo");
    let exe_path = dir.join("casts_demo");
    let artifact = backend
        .compile_artifact(&unit, &CompileOptions::executable(&exe_path))
        .expect("compile casts_demo with -Werror");
    let output = Command::new(&artifact.path)
        .output()
        .expect("run casts_demo");
    assert!(
        output.status.success(),
        "casts_demo failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "b_to_i64=200\nu_to_i64=42\nbig_to_u8=35\nbig_to_u32=291\nroundtrip=42\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_c23_resilient_vwt_destroy_cascades_field_drops_asan() {
    use fermix_abi::{
        AbiType, PrimitiveType, StructResilience, TargetAbi, ValueWitnessFlags,
        compute_frozen_layout,
    };

    let dir = fresh_temp_dir("resilient_vwt_cascade_drop");
    let mut lib = MirModule::new("session_mod", AbiVersion::V1_0);

    lib.extern_fns.push(MirExternFn {
        name: "malloc".to_string(),
        params: vec![MirParam::new("size", MirType::Usize)],
        ret_ty: MirType::Ptr,
    });
    lib.extern_fns.push(MirExternFn {
        name: "free".to_string(),
        params: vec![MirParam::new("ptr", MirType::Ptr)],
        ret_ty: MirType::Unit,
    });

    let safe_string_def = StructDef {
        module: "session_mod".to_string(),
        name: "SafeString".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("ptr", AbiType::Ptr),
            FieldDef::public("len", AbiType::Primitive(PrimitiveType::Usize)),
        ],
    };
    let safe_string_layout = compute_frozen_layout(&safe_string_def, &TargetAbi::host()).unwrap();

    let vec_i64_def = StructDef {
        module: "session_mod".to_string(),
        name: "VecI64".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("data", AbiType::Ptr),
            FieldDef::public("len", AbiType::Primitive(PrimitiveType::Usize)),
        ],
    };
    let vec_i64_layout = compute_frozen_layout(&vec_i64_def, &TargetAbi::host()).unwrap();

    lib.frozen_structs.push(safe_string_def);
    lib.frozen_structs.push(vec_i64_def);

    // Drop impls for SafeString and VecI64
    lib.functions.push(MirFunction {
        name: "__impl_Drop_SafeString_drop".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam::new(
            "self",
            MirType::FrozenStruct("SafeString".to_string()),
        )],
        ret_ty: MirType::Unit,
        locals: vec![MirLocal::new("p", MirType::Ptr)],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "p".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("self".to_string()),
                        field: "ptr".to_string(),
                    },
                },
                Statement::CallVoid {
                    target: CallTarget::ExternC("free".to_string()),
                    args: vec![Operand::Local("p".to_string())],
                },
            ],
            terminator: Terminator::Return(None),
        }],
    });

    lib.functions.push(MirFunction {
        name: "__impl_Drop_VecI64_drop".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam::new(
            "self",
            MirType::FrozenStruct("VecI64".to_string()),
        )],
        ret_ty: MirType::Unit,
        locals: vec![MirLocal::new("d", MirType::Ptr)],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "d".to_string(),
                    rvalue: Rvalue::FrozenFieldGet {
                        target: Operand::Local("self".to_string()),
                        field: "data".to_string(),
                    },
                },
                Statement::CallVoid {
                    target: CallTarget::ExternC("free".to_string()),
                    args: vec![Operand::Local("d".to_string())],
                },
            ],
            terminator: Terminator::Return(None),
        }],
    });

    lib.resilient_structs.push(ResilientStructMir {
        def: StructDef {
            module: "session_mod".to_string(),
            name: "Session".to_string(),
            resilience: StructResilience::Resilient,
            fields: vec![
                FieldDef::private("name", AbiType::FrozenStruct(safe_string_layout)),
                FieldDef::private("items", AbiType::FrozenStruct(vec_i64_layout)),
            ],
        },
        default_inits: Vec::new(),
        field_mir_types: vec![
            (
                "name".to_string(),
                MirType::FrozenStruct("SafeString".to_string()),
            ),
            (
                "items".to_string(),
                MirType::FrozenStruct("VecI64".to_string()),
            ),
        ],
    });

    // Exported helper to populate a Session* with heap-allocated SafeString + VecI64 buffers
    lib.functions.push(MirFunction {
        name: "session_populate".to_string(),
        linkage: Linkage::Exported,
        export_c: true,
        params: vec![MirParam::new(
            "self_ptr",
            MirType::ResilientHandle("Session".to_string()),
        )],
        ret_ty: MirType::Unit,
        locals: vec![
            MirLocal::new("buf1", MirType::Ptr),
            MirLocal::new("buf2", MirType::Ptr),
            MirLocal::new("s", MirType::FrozenStruct("SafeString".to_string())),
            MirLocal::new("v", MirType::FrozenStruct("VecI64".to_string())),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "buf1".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::ExternC("malloc".to_string()),
                        args: vec![Operand::Const(ConstValue::Usize(32))],
                    },
                },
                Statement::Assign {
                    dst: "buf2".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::ExternC("malloc".to_string()),
                        args: vec![Operand::Const(ConstValue::Usize(64))],
                    },
                },
                Statement::Assign {
                    dst: "s".to_string(),
                    rvalue: Rvalue::FrozenStructInit {
                        struct_name: "SafeString".to_string(),
                        fields: vec![
                            ("ptr".to_string(), Operand::Local("buf1".to_string())),
                            ("len".to_string(), Operand::Const(ConstValue::Usize(32))),
                        ],
                    },
                },
                Statement::Assign {
                    dst: "v".to_string(),
                    rvalue: Rvalue::FrozenStructInit {
                        struct_name: "VecI64".to_string(),
                        fields: vec![
                            ("data".to_string(), Operand::Local("buf2".to_string())),
                            ("len".to_string(), Operand::Const(ConstValue::Usize(8))),
                        ],
                    },
                },
                Statement::ResilientLocalFieldSet {
                    self_ptr: Operand::Local("self_ptr".to_string()),
                    struct_name: "Session".to_string(),
                    field: "name".to_string(),
                    value: Operand::Local("s".to_string()),
                },
                Statement::ResilientLocalFieldSet {
                    self_ptr: Operand::Local("self_ptr".to_string()),
                    struct_name: "Session".to_string(),
                    field: "items".to_string(),
                    value: Operand::Local("v".to_string()),
                },
            ],
            terminator: Terminator::Return(None),
        }],
    });

    let backend = C23Backend::new();
    let unit = backend
        .emit_module(&lib, &CodegenOptions::default())
        .expect("emit C23 for session_mod");
    let so_path = dir.join("libsession_mod.so");
    let so_c_path = dir.join("session_mod.c");
    fs::write(&so_c_path, &unit.source_code).unwrap();

    // Compile .so with ASan + UBSan
    let cc_so = Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-shared",
            "-fPIC",
            "-fsanitize=address,undefined",
            "-g",
            so_c_path.to_str().unwrap(),
            "-o",
            so_path.to_str().unwrap(),
        ])
        .output()
        .expect("compile .so with asan");
    assert!(
        cc_so.status.success(),
        "gcc .so failed: {}",
        String::from_utf8_lossy(&cc_so.stderr)
    );

    let vwt_sym = fermix_abi::build_value_witness_table_with_destructor(
        &lib.resilient_structs[0].def,
        AbiVersion::V1_0,
        &TargetAbi::host(),
        true,
    )
    .unwrap()
    .vwt_symbol;

    let host_c = format!(
        r#"#include <assert.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct FermixValueWitnessTable {{
    uint32_t magic;
    uint16_t abi_major;
    uint16_t abi_minor;
    size_t size;
    size_t stride;
    size_t align;
    uint64_t flags;
    void (*init_default)(void *dst);
    void (*init_with_copy)(void *dst, const void *src);
    void (*assign_with_copy)(void *dst, const void *src);
    void (*destroy)(void *val);
}} FermixValueWitnessTable;

extern const FermixValueWitnessTable *{vwt_sym}(void);
extern void session_populate(void *self_ptr);

int main(void) {{
    const FermixValueWitnessTable *vwt = {vwt_sym}();
    assert((vwt->flags & {has_dtor}ULL) != 0);
    void *obj = aligned_alloc(vwt->align < 16 ? 16 : vwt->align, vwt->stride);
    assert(obj != NULL);
    vwt->init_default(obj);
    session_populate(obj);
    vwt->destroy(obj);
    free(obj);
    return 0;
}}
"#,
        has_dtor = ValueWitnessFlags::HAS_DESTRUCTOR
    );
    let host_c_path = dir.join("host.c");
    let host_exe = dir.join("host_asan");
    fs::write(&host_c_path, host_c).unwrap();

    let cc_host = Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fsanitize=address,undefined",
            "-g",
            host_c_path.to_str().unwrap(),
            so_path.to_str().unwrap(),
            "-Wl,-rpath",
            dir.to_str().unwrap(),
            "-o",
            host_exe.to_str().unwrap(),
        ])
        .output()
        .expect("compile host_asan");
    assert!(
        cc_host.status.success(),
        "gcc host failed: {}",
        String::from_utf8_lossy(&cc_host.stderr)
    );

    let run = Command::new(&host_exe)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run host_asan");
    assert!(
        run.status.success(),
        "ASan/LSan failed!\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}
