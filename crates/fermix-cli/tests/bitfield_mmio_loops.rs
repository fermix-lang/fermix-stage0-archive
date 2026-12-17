//! Stage-0 end-to-end contract tests for compact bitfields (`@bitfield`/`@bits`/`@bf_get`/`@bf_set`),
//! typed MMIO registers (`@mmio`/`@mmio_read`/`@mmio_write`), bounded loops (`loop(max = N)`),
//! `@no_recursion` call-graph acyclicity, and `.h` static budget metadata (#43 P3.2 & P3.3).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fermix_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fermix"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fermix_p32_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn stage0_bitfield_mmio_bounded_loops_e2e() {
    let bin = fermix_bin();
    let fixture = repo_root().join("bootstrap/stage1/tests/test_bitfield_mmio_loops.fmx");
    let work = temp_dir("e2e");

    // 1. Stage-0 check passes cleanly.
    let chk = Command::new(&bin)
        .args(["check", fixture.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "fermix check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    // 2. Stage-0 emit --lib --profile=freestanding --c-std=c99 verifies volatile MMIO,
    //    bitfield helpers, and `.h` static budget macros.
    let lib_prefix = work.join("p32_fs_c99");
    let emit99 = Command::new(&bin)
        .args([
            "emit",
            "--lib",
            "--profile=freestanding",
            "--c-std=c99",
            fixture.to_str().unwrap(),
            lib_prefix.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        emit99.status.success(),
        "freestanding c99 --lib emit failed: {}",
        String::from_utf8_lossy(&emit99.stderr)
    );
    let c99_src = fs::read_to_string(work.join("p32_fs_c99.c")).unwrap();
    let h99_src = fs::read_to_string(work.join("p32_fs_c99.h")).unwrap();
    assert!(c99_src.contains("fmx_bf_get("));
    assert!(c99_src.contains("fmx_bf_set("));
    assert!(c99_src.contains("volatile uint32_t*"));
    assert!(!c99_src.contains("#include <stdio.h>"));

    assert!(h99_src.contains("FMX_STATIC_BUDGET(bounded_sum_even)"));
    assert!(h99_src.contains("#define FMX_MAX_LOOP_ITERS_bounded_sum_even 16u"));
    assert!(h99_src.contains("#define FMX_EST_STACK_BYTES_bounded_sum_even "));
    assert!(h99_src.contains("#define FMX_MAX_LOOP_ITERS_bounded_cap_10 10u"));
    assert!(h99_src.contains("#define FMX_MAX_LOOP_ITERS_status_extract_mode 0u"));

    // 3. Stage-0 `--profile=verify` Lean 4 projection emits bit-width & loop termination obligations.
    let lean_out = work.join("p32_verify.lean");
    let emit_lean = Command::new(&bin)
        .args([
            "emit",
            "--profile=verify",
            fixture.to_str().unwrap(),
            lean_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        emit_lean.status.success(),
        "emit --profile=verify failed: {}",
        String::from_utf8_lossy(&emit_lean.stderr)
    );
    let lean_src = fs::read_to_string(&lean_out).unwrap();
    assert!(lean_src.contains("status_extract_mode"));
    assert!(lean_src.contains("Bounded loop #0 termination variant (max = 16)"));
    assert!(lean_src.contains("Bounded loop #0 termination variant (max = 10)"));
    assert!(lean_src.contains("MotorStatusBits.enabled"));
    assert!(lean_src.contains("MotorStatusBits.mode"));
    assert!(lean_src.contains("MotorStatusBits.fault"));
    assert!(!lean_src.contains("sorry"));

    // 4. Native run & strict pedantic C99/C89 compile checks when gcc/clang is available.
    for cc in ["gcc", "clang"] {
        let probe = Command::new(cc).arg("--version").output();
        if probe.is_ok_and(|o| o.status.success()) {
            let run_out = Command::new(&bin)
                .args(["run", fixture.to_str().unwrap()])
                .output()
                .unwrap();
            assert!(
                run_out.status.success(),
                "fermix run failed (code={:?}):\nstdout: {}\nstderr: {}",
                run_out.status.code(),
                String::from_utf8_lossy(&run_out.stdout),
                String::from_utf8_lossy(&run_out.stderr)
            );

            let obj99 = work.join("p32_fs_c99.o");
            let cc99 = Command::new(cc)
                .args([
                    "-std=c99",
                    "-pedantic",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                    work.join("p32_fs_c99.c").to_str().unwrap(),
                    "-o",
                    obj99.to_str().unwrap(),
                ])
                .output()
                .unwrap();
            assert!(
                cc99.status.success(),
                "{cc} freestanding c99 compile failed:\n{}",
                String::from_utf8_lossy(&cc99.stderr)
            );
            break;
        }
    }

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn stage0_bitfield_mmio_loops_negative_diagnostics() {
    let bin = fermix_bin();
    let work = temp_dir("neg");

    let cases: &[(&str, &str, &str)] = &[
        (
            "mmio_ro_const_write",
            "E1008",
            r#"module neg_mmio1;
@mmio(0x4000_1000, RO) const SR: u32 = 0;
fn bad() using (Mem) {
    raw(Mem) { @mmio_write(SR, 1); }
}
"#,
        ),
        (
            "mmio_wo_const_read",
            "E1008",
            r#"module neg_mmio2;
@mmio(0x4000_1004, WO) const TX: u32 = 0;
fn bad() -> u32 using (Mem) {
    return raw(Mem) { @mmio_read(TX) };
}
"#,
        ),
        (
            "mmio_local_ro_write",
            "E1008",
            r#"module neg_mmio3;
fn bad(addr: usize) using (Mem) {
    let reg: usize = @mmio.[u32](addr, RO);
    raw(Mem) { @mmio_write.[u32](reg, 42); }
}
"#,
        ),
        (
            "mmio_local_wo_read",
            "E1008",
            r#"module neg_mmio4;
fn bad(addr: usize) -> u32 using (Mem) {
    let reg: usize = @mmio.[u32](addr, WO);
    return raw(Mem) { @mmio_read.[u32](reg) };
}
"#,
        ),
        (
            "mmio_missing_raw_mem",
            "E2007",
            r#"module neg_mmio5;
@mmio(0x4000_1000, RO) const SR: u32 = 0;
fn bad() -> u32 {
    return @mmio_read(SR);
}
"#,
        ),
        (
            "bf_set_const_overflow",
            "E3003",
            r#"module neg_bf1;
fn bad(r: u8) -> u8 {
    return @bf_set.[u8](r, 1, 3, 8);
}
"#,
        ),
        (
            "bf_get_range_overflow",
            "E3003",
            r#"module neg_bf2;
fn bad(r: u8) -> u8 {
    return @bf_get.[u8](r, 6, 4);
}
"#,
        ),
        (
            "bitfield_overlap",
            "E3003",
            r#"module neg_bf3;
@bitfield(u8)
struct BadReg {
    @bits(0, 4) a: u8,
    @bits(3, 4) b: u8,
}
"#,
        ),
        (
            "loop_max_zero",
            "E3003",
            r#"module neg_loop1;
fn bad() {
    loop(max = 0) {
        break;
    }
}
"#,
        ),
        (
            "no_recursion_direct",
            "E3004",
            r#"module neg_rec1;
@no_recursion
fn spin(n: i64) -> i64 {
    if n <= 0 { return 0; }
    return spin(n - 1);
}
"#,
        ),
        (
            "no_recursion_mutual",
            "E3004",
            r#"module neg_rec2;
@no_recursion
fn ping(n: i64) -> i64 {
    if n <= 0 { return 0; }
    return pong(n - 1);
}
fn pong(n: i64) -> i64 {
    return ping(n);
}
"#,
        ),
    ];

    for (name, expected_code, src) in cases {
        let p = work.join(format!("{name}.fmx"));
        fs::write(&p, src).unwrap();
        let out = Command::new(&bin)
            .args(["check", p.to_str().unwrap()])
            .output()
            .unwrap();
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success(),
            "case `{name}` unexpectedly succeeded:\n{combined}"
        );
        assert!(
            combined.contains(expected_code),
            "case `{name}` expected `{expected_code}`, got:\n{combined}"
        );
    }

    let _ = fs::remove_dir_all(&work);
}
