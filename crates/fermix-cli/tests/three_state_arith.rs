//! Stage-0 end-to-end contract tests for three-state explicit arithmetic
//! semantics (`@sat_*`, `@wrap_*`, `@checked_*`, #43 P3.1 / #35 E5).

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
        "fermix_p31_{tag}_{}_{}",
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
fn stage0_three_state_arith_check_emit_run_and_verify() {
    let bin = fermix_bin();
    let fixture = repo_root().join("bootstrap/stage1/tests/test_three_state_arith.fmx");
    let work = temp_dir("e2e");

    // 1. Stage-0 check must pass cleanly.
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

    // 2. Stage-0 emit (--profile=freestanding --c-std=c99 & --c-std=c89) must emit zero-UB helpers
    //    without stdio/stdlib/string headers in freestanding mode.
    let c99_out = work.join("arith_fs_c99.c");
    let emit99 = Command::new(&bin)
        .args([
            "emit",
            "--profile=freestanding",
            "--c-std=c99",
            fixture.to_str().unwrap(),
            c99_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        emit99.status.success(),
        "freestanding c99 emit failed: {}",
        String::from_utf8_lossy(&emit99.stderr)
    );
    let c99_src = fs::read_to_string(&c99_out).unwrap();
    assert!(c99_src.contains("FMX_DEF_U_ARITH"));
    assert!(c99_src.contains("FMX_DEF_I_ARITH"));
    assert!(c99_src.contains("fmx_sat_add_u8("));
    assert!(c99_src.contains("fmx_sat_clamp_u8("));
    assert!(c99_src.contains("fmx_checked_mul_i64("));
    assert!(!c99_src.contains("#include <stdio.h>"));
    assert!(!c99_src.contains("#include <stdlib.h>"));

    let c89_out = work.join("arith_c89.c");
    let emit89 = Command::new(&bin)
        .args([
            "emit",
            "--c-std=c89",
            fixture.to_str().unwrap(),
            c89_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        emit89.status.success(),
        "c89 emit failed: {}",
        String::from_utf8_lossy(&emit89.stderr)
    );

    // 3. Stage-0 `--profile=verify` Lean 4 projection must project `@sat_add` / `@sat_clamp` / `@wrap_add`.
    let lean_out = work.join("arith_verify.lean");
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
    assert!(lean_src.contains("theorem obligation_0"));
    assert!(lean_src.contains("pwm_boost_u8"));
    assert!(lean_src.contains("pwm_clamp_u8"));
    assert!(lean_src.contains("wrap_counter_u8"));
    assert!(!lean_src.contains("sorry"));

    // 4. When `gcc` or `clang` is available on PATH, run Stage-0 native execution AND
    //    verify strict pedantic freestanding C99 & C89 compilation.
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

            let obj99 = work.join("arith_fs_c99.o");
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
                    c99_out.to_str().unwrap(),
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

            let obj89 = work.join("arith_c89.o");
            let cc89 = Command::new(cc)
                .args([
                    "-std=c89",
                    "-pedantic",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                    c89_out.to_str().unwrap(),
                    "-o",
                    obj89.to_str().unwrap(),
                ])
                .output()
                .unwrap();
            assert!(
                cc89.status.success(),
                "{cc} c89 compile failed:\n{}",
                String::from_utf8_lossy(&cc89.stderr)
            );
            break;
        }
    }

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn stage0_three_state_arith_negative_diagnostics() {
    let bin = fermix_bin();
    let work = temp_dir("neg");

    let cases: &[(&str, &str, &str)] = &[
        (
            "non_int_type_arg",
            "E1006",
            r#"module neg1;
fn bad(a: bool, b: bool) -> bool {
    return @sat_add.[bool](a, b);
}
"#,
        ),
        (
            "missing_inout_on_checked",
            "E1007",
            r#"module neg2;
fn bad(a: u8, b: u8) -> bool {
    var out: u8 = 0;
    return @checked_add.[u8](a, b, out);
}
"#,
        ),
        (
            "wrong_arity",
            "E1007",
            r#"module neg3;
fn bad(a: u8, b: u8) -> u8 {
    return @sat_clamp.[u8](a, b);
}
"#,
        ),
        (
            "immutable_let_out",
            "E1008",
            r#"module neg4;
fn bad(a: u8, b: u8) -> bool {
    let out: u8 = 0;
    return @checked_add.[u8](a, b, inout out);
}
"#,
        ),
        (
            "aliasing_in_checked",
            "E1003",
            r#"module neg5;
fn bad(a: u8) -> bool {
    var x: u8 = a;
    return @checked_add.[u8](x, 1, inout x);
}
"#,
        ),
        (
            "removed_saturating_alias",
            "E1005",
            r#"module neg6;
fn bad(a: u8, b: u8) -> u8 {
    let x = @saturating_add.[u8](a, b);
    return a;
}
"#,
        ),
        (
            "removed_wrapping_alias",
            "E1005",
            r#"module neg7;
fn bad(a: u8, b: u8) -> u8 {
    let x = @wrapping_add.[u8](a, b);
    return a;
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
