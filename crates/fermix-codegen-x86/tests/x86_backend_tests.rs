#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use fermix_abi::AbiVersion;
use fermix_codegen::{
    Backend, BasicBlock, BinOp, C23Backend, CallTarget, CodegenOptions, CompileOptions, ConstValue,
    Linkage, MirExternFn, MirFunction, MirLocal, MirModule, MirParam, MirType, Operand, Rvalue,
    Statement, Terminator, UnaryOp,
};
use fermix_codegen_x86::X86_64Backend;

/// Builds a multi-function `MirModule` exercising:
/// - `ForRange` structured loops
/// - `inout` pointer parameter swap & mutation
/// - Collatz 3n+1 step counting via CFG basic blocks (`Branch`, `Goto`, `Rem`, `Div`, `Mul`, `Add`)
/// - `ExternC` foreign C call (`labs`)
/// - `i64`, `i32`, `u64`, `bool` arithmetic, comparisons, logical ops, and `PrintLine`
fn build_comprehensive_module() -> MirModule {
    let mut module = MirModule::new("fermix_x86_showcase", AbiVersion::V1_0);

    // extern "C" fn labs(x: i64) -> i64;
    module.extern_fns.push(MirExternFn {
        name: "labs".to_string(),
        params: vec![MirParam::new("x", MirType::I64)],
        ret_ty: MirType::I64,
    });

    // fn swap_and_add(inout a: i64, inout b: i64, delta: i64) -> i64
    // Swaps *a and *b, adds delta to *a, and returns (*a + *b).
    let swap_and_add = MirFunction {
        name: "swap_and_add".to_string(),
        linkage: Linkage::Exported,
        export_c: false,
        params: vec![
            MirParam::inout("a", MirType::I64),
            MirParam::inout("b", MirType::I64),
            MirParam::new("delta", MirType::I64),
        ],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("tmp", MirType::I64),
            MirLocal::new("sum", MirType::I64),
        ],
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
                Statement::Assign {
                    dst: "a".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("a".to_string()),
                        rhs: Operand::Local("delta".to_string()),
                    },
                },
                Statement::Assign {
                    dst: "sum".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("a".to_string()),
                        rhs: Operand::Local("b".to_string()),
                    },
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("sum".to_string()))),
        }],
    };

    // fn collatz_steps(n: i64) -> i64
    let collatz_steps = MirFunction {
        name: "collatz_steps".to_string(),
        linkage: Linkage::Exported,
        export_c: false,
        params: vec![MirParam::new("n", MirType::I64)],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("cur", MirType::I64),
            MirLocal::new("steps", MirType::I64),
            MirLocal::new("is_gt1", MirType::Bool),
            MirLocal::new("rem", MirType::I64),
            MirLocal::new("is_even", MirType::Bool),
            MirLocal::new("triple", MirType::I64),
        ],
        blocks: vec![
            BasicBlock {
                label: "entry".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "cur".to_string(),
                        rvalue: Rvalue::Use(Operand::Local("n".to_string())),
                    },
                    Statement::Assign {
                        dst: "steps".to_string(),
                        rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(0))),
                    },
                ],
                terminator: Terminator::Goto("loop_cond".to_string()),
            },
            BasicBlock {
                label: "loop_cond".to_string(),
                statements: vec![Statement::Assign {
                    dst: "is_gt1".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Gt,
                        lhs: Operand::Local("cur".to_string()),
                        rhs: Operand::Const(ConstValue::I64(1)),
                    },
                }],
                terminator: Terminator::Branch {
                    cond: Operand::Local("is_gt1".to_string()),
                    then_bb: "loop_body".to_string(),
                    else_bb: "done".to_string(),
                },
            },
            BasicBlock {
                label: "loop_body".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "rem".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Rem,
                            lhs: Operand::Local("cur".to_string()),
                            rhs: Operand::Const(ConstValue::I64(2)),
                        },
                    },
                    Statement::Assign {
                        dst: "is_even".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Eq,
                            lhs: Operand::Local("rem".to_string()),
                            rhs: Operand::Const(ConstValue::I64(0)),
                        },
                    },
                ],
                terminator: Terminator::Branch {
                    cond: Operand::Local("is_even".to_string()),
                    then_bb: "even_branch".to_string(),
                    else_bb: "odd_branch".to_string(),
                },
            },
            BasicBlock {
                label: "even_branch".to_string(),
                statements: vec![Statement::Assign {
                    dst: "cur".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Div,
                        lhs: Operand::Local("cur".to_string()),
                        rhs: Operand::Const(ConstValue::I64(2)),
                    },
                }],
                terminator: Terminator::Goto("inc_step".to_string()),
            },
            BasicBlock {
                label: "odd_branch".to_string(),
                statements: vec![
                    Statement::Assign {
                        dst: "triple".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Mul,
                            lhs: Operand::Local("cur".to_string()),
                            rhs: Operand::Const(ConstValue::I64(3)),
                        },
                    },
                    Statement::Assign {
                        dst: "cur".to_string(),
                        rvalue: Rvalue::Binary {
                            op: BinOp::Add,
                            lhs: Operand::Local("triple".to_string()),
                            rhs: Operand::Const(ConstValue::I64(1)),
                        },
                    },
                ],
                terminator: Terminator::Goto("inc_step".to_string()),
            },
            BasicBlock {
                label: "inc_step".to_string(),
                statements: vec![Statement::Assign {
                    dst: "steps".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local("steps".to_string()),
                        rhs: Operand::Const(ConstValue::I64(1)),
                    },
                }],
                terminator: Terminator::Goto("loop_cond".to_string()),
            },
            BasicBlock {
                label: "done".to_string(),
                statements: vec![],
                terminator: Terminator::Return(Some(Operand::Local("steps".to_string()))),
            },
        ],
    };

    // fn sum_squares_for(limit: i64) -> i64 using structured ForRange
    let sum_squares_for = MirFunction {
        name: "sum_squares_for".to_string(),
        linkage: Linkage::Internal,
        export_c: false,
        params: vec![MirParam::new("limit", MirType::I64)],
        ret_ty: MirType::I64,
        locals: vec![
            MirLocal::new("acc", MirType::I64),
            MirLocal::new("sq", MirType::I64),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                Statement::Assign {
                    dst: "acc".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(0))),
                },
                Statement::ForRange {
                    var: "i".to_string(),
                    start: Operand::Const(ConstValue::I64(1)),
                    end: Operand::Local("limit".to_string()),
                    body: vec![
                        Statement::Assign {
                            dst: "sq".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Mul,
                                lhs: Operand::Local("i".to_string()),
                                rhs: Operand::Local("i".to_string()),
                            },
                        },
                        Statement::Assign {
                            dst: "acc".to_string(),
                            rvalue: Rvalue::Binary {
                                op: BinOp::Add,
                                lhs: Operand::Local("acc".to_string()),
                                rhs: Operand::Local("sq".to_string()),
                            },
                        },
                    ],
                },
            ],
            terminator: Terminator::Return(Some(Operand::Local("acc".to_string()))),
        }],
    };

    // fn main() -> i32
    let main_fn = MirFunction {
        name: "main".to_string(),
        linkage: Linkage::EntryMain,
        export_c: false,
        params: vec![],
        ret_ty: MirType::I32,
        locals: vec![
            MirLocal::new("x", MirType::I64),
            MirLocal::new("y", MirType::I64),
            MirLocal::new("swap_sum", MirType::I64),
            MirLocal::new("c27", MirType::I64),
            MirLocal::new("c871", MirType::I64),
            MirLocal::new("sq_sum", MirType::I64),
            MirLocal::new("neg_val", MirType::I64),
            MirLocal::new("abs_val", MirType::I64),
            MirLocal::new("u_a", MirType::U64),
            MirLocal::new("u_div", MirType::U64),
            MirLocal::new("i32_val", MirType::I32),
            MirLocal::new("flag_ok", MirType::Bool),
            MirLocal::new("flag_not", MirType::Bool),
        ],
        blocks: vec![BasicBlock {
            label: "entry".to_string(),
            statements: vec![
                // 1. inout swap & mutate: x=10, y=32, delta=5 -> after swap+add: x=37, y=10, sum=47
                Statement::Assign {
                    dst: "x".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(10))),
                },
                Statement::Assign {
                    dst: "y".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::I64(32))),
                },
                Statement::Assign {
                    dst: "swap_sum".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("swap_and_add".to_string()),
                        args: vec![
                            Operand::Local("x".to_string()),
                            Operand::Local("y".to_string()),
                            Operand::Const(ConstValue::I64(5)),
                        ],
                    },
                },
                Statement::PrintLine {
                    label: "x_after_swap".to_string(),
                    value: Operand::Local("x".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "y_after_swap".to_string(),
                    value: Operand::Local("y".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "swap_sum".to_string(),
                    value: Operand::Local("swap_sum".to_string()),
                    ty: MirType::I64,
                },
                // 2. Collatz 3n+1 step counts
                Statement::Assign {
                    dst: "c27".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("collatz_steps".to_string()),
                        args: vec![Operand::Const(ConstValue::I64(27))],
                    },
                },
                Statement::Assign {
                    dst: "c871".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("collatz_steps".to_string()),
                        args: vec![Operand::Const(ConstValue::I64(871))],
                    },
                },
                Statement::PrintLine {
                    label: "collatz_27".to_string(),
                    value: Operand::Local("c27".to_string()),
                    ty: MirType::I64,
                },
                Statement::PrintLine {
                    label: "collatz_871".to_string(),
                    value: Operand::Local("c871".to_string()),
                    ty: MirType::I64,
                },
                // 3. Structured ForRange loop: sum of i^2 for i in 1..11 = 385
                Statement::Assign {
                    dst: "sq_sum".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::Local("sum_squares_for".to_string()),
                        args: vec![Operand::Const(ConstValue::I64(11))],
                    },
                },
                Statement::PrintLine {
                    label: "for_range_sq_sum".to_string(),
                    value: Operand::Local("sq_sum".to_string()),
                    ty: MirType::I64,
                },
                // 4. ExternC call: labs(-1337) == 1337
                Statement::Assign {
                    dst: "neg_val".to_string(),
                    rvalue: Rvalue::Unary {
                        op: UnaryOp::Neg,
                        operand: Operand::Const(ConstValue::I64(1337)),
                    },
                },
                Statement::Assign {
                    dst: "abs_val".to_string(),
                    rvalue: Rvalue::Call {
                        target: CallTarget::ExternC("labs".to_string()),
                        args: vec![Operand::Local("neg_val".to_string())],
                    },
                },
                Statement::PrintLine {
                    label: "extern_c_labs".to_string(),
                    value: Operand::Local("abs_val".to_string()),
                    ty: MirType::I64,
                },
                // 5. u64 unsigned division, i32 subtraction, and bool branchless cmov print
                Statement::Assign {
                    dst: "u_a".to_string(),
                    rvalue: Rvalue::Use(Operand::Const(ConstValue::U64(1_000_000_007))),
                },
                Statement::Assign {
                    dst: "u_div".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Div,
                        lhs: Operand::Local("u_a".to_string()),
                        rhs: Operand::Const(ConstValue::U64(97)),
                    },
                },
                Statement::PrintLine {
                    label: "u64_div".to_string(),
                    value: Operand::Local("u_div".to_string()),
                    ty: MirType::U64,
                },
                Statement::Assign {
                    dst: "i32_val".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::Sub,
                        lhs: Operand::Const(ConstValue::I32(100)),
                        rhs: Operand::Const(ConstValue::I32(142)),
                    },
                },
                Statement::PrintLine {
                    label: "i32_sub".to_string(),
                    value: Operand::Local("i32_val".to_string()),
                    ty: MirType::I32,
                },
                Statement::Assign {
                    dst: "flag_ok".to_string(),
                    rvalue: Rvalue::Binary {
                        op: BinOp::And,
                        lhs: Operand::Const(ConstValue::Bool(true)),
                        rhs: Operand::Const(ConstValue::Bool(true)),
                    },
                },
                Statement::Assign {
                    dst: "flag_not".to_string(),
                    rvalue: Rvalue::Unary {
                        op: UnaryOp::Not,
                        operand: Operand::Local("flag_ok".to_string()),
                    },
                },
                Statement::PrintLine {
                    label: "bool_true".to_string(),
                    value: Operand::Local("flag_ok".to_string()),
                    ty: MirType::Bool,
                },
                Statement::PrintLine {
                    label: "bool_false".to_string(),
                    value: Operand::Local("flag_not".to_string()),
                    ty: MirType::Bool,
                },
            ],
            terminator: Terminator::Return(Some(Operand::Const(ConstValue::I32(0)))),
        }],
    };

    module.functions.push(swap_and_add);
    module.functions.push(collatz_steps);
    module.functions.push(sum_squares_for);
    module.functions.push(main_fn);
    module
}

fn temp_bin_path(name: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp/fermix-x86-tests");
    std::fs::create_dir_all(&dir).expect("create /tmp/fermix-x86-tests");
    dir.join(name)
}

#[test]
fn test_e2e_equivalence_with_c23_backend() {
    let module = build_comprehensive_module();
    let codegen_opts = CodegenOptions::default();

    let x86_backend = X86_64Backend::new();
    let c23_backend = C23Backend::new();
    assert_eq!(x86_backend.name(), "x86_64-sysv-asm");

    let x86_bin = temp_bin_path("equiv_x86_bin");
    let c23_bin = temp_bin_path("equiv_c23_bin");

    let x86_artifact = x86_backend
        .compile_module(
            &module,
            &codegen_opts,
            &CompileOptions::executable(&x86_bin),
        )
        .expect("X86_64Backend compile_module failed");
    assert_eq!(x86_artifact.compiler_used, "fermix-x86_64-asm+as");

    let c23_artifact = c23_backend
        .compile_module(
            &module,
            &codegen_opts,
            &CompileOptions::executable(&c23_bin),
        )
        .expect("C23Backend compile_module failed");

    let x86_run = Command::new(&x86_artifact.path)
        .output()
        .expect("failed to execute x86_64 binary");
    let c23_run = Command::new(&c23_artifact.path)
        .output()
        .expect("failed to execute c23 binary");

    assert!(
        x86_run.status.success(),
        "x86 binary exited with {:?}",
        x86_run.status
    );
    assert!(
        c23_run.status.success(),
        "c23 binary exited with {:?}",
        c23_run.status
    );

    let x86_stdout = String::from_utf8(x86_run.stdout).expect("valid utf8");
    let c23_stdout = String::from_utf8(c23_run.stdout).expect("valid utf8");

    println!("=== X86_64Backend stdout ===\n{x86_stdout}");
    assert_eq!(
        x86_stdout, c23_stdout,
        "X86_64Backend and C23Backend must produce 100% identical runtime output"
    );

    // Spot-check expected mathematical invariants.
    assert!(x86_stdout.contains("x_after_swap=37\n"));
    assert!(x86_stdout.contains("y_after_swap=10\n"));
    assert!(x86_stdout.contains("swap_sum=47\n"));
    assert!(x86_stdout.contains("collatz_27=111\n"));
    assert!(x86_stdout.contains("collatz_871=178\n"));
    assert!(x86_stdout.contains("for_range_sq_sum=385\n"));
    assert!(x86_stdout.contains("extern_c_labs=1337\n"));
    assert!(x86_stdout.contains("i32_sub=-42\n"));
    assert!(x86_stdout.contains("bool_true=true\n"));
    assert!(x86_stdout.contains("bool_false=false\n"));
}

#[test]
fn test_dwarf_debug_line_section_present() {
    let module = build_comprehensive_module();
    let codegen_opts = CodegenOptions::default();
    let x86_backend = X86_64Backend::new();

    let unit = x86_backend
        .emit_module(&module, &codegen_opts)
        .expect("emit_module failed");
    assert!(
        unit.source_code
            .contains(".file 1 \"fermix_x86_showcase.fmx\""),
        "emitted assembly must contain DWARF .file directive"
    );
    assert!(
        unit.source_code.contains(".loc 1 "),
        "emitted assembly must contain DWARF .loc directives"
    );

    let bin_path = temp_bin_path("dwarf_check_bin");
    let artifact = x86_backend
        .compile_artifact(&unit, &CompileOptions::executable(&bin_path))
        .expect("compile_artifact failed");

    let readelf = Command::new("readelf")
        .args(["-S"])
        .arg(&artifact.path)
        .output()
        .expect("failed to invoke readelf");
    assert!(readelf.status.success(), "readelf -S failed");

    let sections = String::from_utf8_lossy(&readelf.stdout);
    let debug_line_row = sections
        .lines()
        .find(|line| line.contains(".debug_line"))
        .expect("ELF binary must contain a real DWARF .debug_line section");
    println!("=== readelf -S DWARF verification ===\n{debug_line_row}");
}

#[test]
fn test_compile_latency_benchmark_x86_vs_c23() {
    let module = build_comprehensive_module();
    let codegen_opts = CodegenOptions::default();
    let x86_backend = X86_64Backend::new();
    let c23_backend = C23Backend::new();

    let iterations = 5usize;

    // Warm-up run for both backends so filesystem/binary page caches are warm.
    let _ = x86_backend
        .compile_module(
            &module,
            &codegen_opts,
            &CompileOptions::executable(temp_bin_path("bench_warmup_x86")),
        )
        .expect("warmup x86");
    let _ = c23_backend
        .compile_module(
            &module,
            &codegen_opts,
            &CompileOptions::executable(temp_bin_path("bench_warmup_c23")),
        )
        .expect("warmup c23");

    let mut x86_emit_total_us = 0u128;
    let mut x86_total_us = 0u128;
    for i in 0..iterations {
        let out = temp_bin_path(&format!("bench_x86_{i}"));
        let t0 = Instant::now();
        let unit = x86_backend.emit_module(&module, &codegen_opts).unwrap();
        let t_emit = t0.elapsed();
        x86_backend
            .compile_artifact(&unit, &CompileOptions::executable(&out))
            .unwrap();
        let t_all = t0.elapsed();
        x86_emit_total_us += t_emit.as_micros();
        x86_total_us += t_all.as_micros();
    }

    let mut c23_emit_total_us = 0u128;
    let mut c23_total_us = 0u128;
    for i in 0..iterations {
        let out = temp_bin_path(&format!("bench_c23_{i}"));
        let t0 = Instant::now();
        let unit = c23_backend.emit_module(&module, &codegen_opts).unwrap();
        let t_emit = t0.elapsed();
        c23_backend
            .compile_artifact(&unit, &CompileOptions::executable(&out))
            .unwrap();
        let t_all = t0.elapsed();
        c23_emit_total_us += t_emit.as_micros();
        c23_total_us += t_all.as_micros();
    }

    let x86_avg_ms = (x86_total_us as f64) / (iterations as f64) / 1000.0;
    let x86_emit_avg_us = (x86_emit_total_us as f64) / (iterations as f64);
    let c23_avg_ms = (c23_total_us as f64) / (iterations as f64) / 1000.0;
    let c23_emit_avg_us = (c23_emit_total_us as f64) / (iterations as f64);
    let speedup = c23_avg_ms / x86_avg_ms;

    println!("=== Compile Latency Benchmark ({iterations} iterations) ===");
    println!(
        "X86_64Backend (emit + as + link): avg = {x86_avg_ms:.2} ms (emit avg = {x86_emit_avg_us:.1} us)"
    );
    println!(
        "C23Backend    (emit + gcc)      : avg = {c23_avg_ms:.2} ms (emit avg = {c23_emit_avg_us:.1} us)"
    );
    println!("Speedup (C23 / X86_64)          : {speedup:.2}x");

    assert!(x86_avg_ms > 0.0 && c23_avg_ms > 0.0);
}
