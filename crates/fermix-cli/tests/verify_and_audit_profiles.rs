//! End-to-end Stage-0 verification for Phase 2.2 (`--profile=verify` / `emit-lean`,
//! `fmx-lean-v1` schema) and Phase 2.3 (`--profile=audit` `export "C"` parameter &
//! contract audit assertions across C23 / C99 / C89).

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_tmp_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "fermix_verify_audit_{tag}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn find_tool(name: &str) -> Option<&str> {
    if Command::new(name)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some(name);
    }
    None
}

#[test]
fn stage0_verify_profile_and_emit_lean_contract() {
    let fermix_bin = PathBuf::from(env!("CARGO_BIN_EXE_fermix"));
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture = workspace_root.join("bootstrap/stage1/tests/test_verify_and_audit.fmx");
    assert!(fixture.exists(), "missing fixture: {}", fixture.display());

    let tmp_dir = unique_tmp_dir("verify");
    let lean_via_profile = tmp_dir.join("via_profile.lean");
    let lean_via_subcmd = tmp_dir.join("via_subcmd.lean");

    let out1 = Command::new(&fermix_bin)
        .current_dir(&workspace_root)
        .args([
            "emit",
            "--profile=verify",
            fixture.to_str().unwrap(),
            lean_via_profile.to_str().unwrap(),
        ])
        .output()
        .expect("run fermix emit --profile=verify");
    assert!(
        out1.status.success(),
        "emit --profile=verify failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );

    let out2 = Command::new(&fermix_bin)
        .current_dir(&workspace_root)
        .args([
            "emit-lean",
            fixture.to_str().unwrap(),
            lean_via_subcmd.to_str().unwrap(),
        ])
        .output()
        .expect("run fermix emit-lean");
    assert!(
        out2.status.success(),
        "emit-lean failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );

    let lean1 = std::fs::read_to_string(&lean_via_profile).unwrap();
    let lean2 = std::fs::read_to_string(&lean_via_subcmd).unwrap();
    assert_eq!(
        lean1, lean2,
        "emit --profile=verify and emit-lean must match"
    );

    assert!(lean1.contains("-- fermix1 emit-lean schema: fmx-lean-v1"));
    assert!(lean1.contains("namespace FermixObligation"));
    assert!(lean1.contains("inductive SensorState where"));
    assert!(lean1.contains("structure Sample where"));
    assert!(lean1.contains("theorem obligation_0"));
    assert!(lean1.contains("#print axioms obligation_0"));
    assert!(
        !lean1.contains("\nimport "),
        "must have zero external imports"
    );
    assert!(!lean1.contains("sorry"), "must contain zero sorry");

    if let Some(lean) = find_tool("lean") {
        let check = Command::new(lean)
            .args([
                "-D",
                "warningAsError=true",
                lean_via_profile.to_str().unwrap(),
            ])
            .output()
            .expect("run lean -D warningAsError=true");
        assert!(
            check.status.success(),
            "lean kernel check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
        assert!(
            !combined.contains("sorryAx"),
            "sorryAx detected in lean output:\n{combined}"
        );
        assert!(
            combined.contains("FermixObligation.obligation_0"),
            "expected #print axioms output:\n{combined}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn stage0_audit_profile_export_c_assertions_and_c_std_compat() {
    let fermix_bin = PathBuf::from(env!("CARGO_BIN_EXE_fermix"));
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture = workspace_root.join("bootstrap/stage1/tests/test_verify_and_audit.fmx");
    assert!(fixture.exists(), "missing fixture: {}", fixture.display());

    let tmp_dir = unique_tmp_dir("audit");
    for (tag, std_flag) in [("c23", "c23"), ("c99", "c99"), ("c89", "c89")] {
        let prefix = tmp_dir.join(format!("audit_{tag}"));
        let out = Command::new(&fermix_bin)
            .current_dir(&workspace_root)
            .args([
                "emit",
                "--lib",
                "--profile=audit",
                &format!("--c-std={std_flag}"),
                fixture.to_str().unwrap(),
                prefix.to_str().unwrap(),
            ])
            .output()
            .expect("run fermix emit --lib --profile=audit");
        assert!(
            out.status.success(),
            "emit --profile=audit --c-std={std_flag} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let c_text = std::fs::read_to_string(format!("{}.c", prefix.display())).unwrap();
        assert!(c_text.contains("#define FMX_TRAP_AUDIT 4"));
        assert!(c_text.contains("audit: null slice pointer for `buf`"));
        assert!(c_text.contains("audit: invalid enum discriminant for `st`"));
        assert!(c_text.contains("audit: null inout pointer for `s`"));
        assert!(c_text.contains("FMX_TRAP_MSG(FMX_TRAP_AUDIT, \"where clause violated"));
    }

    if let Some(gcc) = find_tool("gcc") {
        let host_c = tmp_dir.join("host_audit.c");
        std::fs::write(
            &host_c,
            r#"#include <setjmp.h>
#include <stddef.h>
#include <stdint.h>

static jmp_buf g_env;
static int g_code = 0;

#define FMX_TRAP(code) do { g_code = (int)(code); longjmp(g_env, 1); } while (0)

#include "audit_c99.c"

int main(void) {
    uint8_t buf[2] = {3, 4};
    fermix_enum_SensorState st_idle = {0};
    fermix_enum_SensorState st_active = {0};
    fermix_enum_SensorState st_bad = {0};
    fermix_frozen_Sample s = {0};
    st_idle.tag = 0u;
    st_active.tag = 1u;
    st_bad.tag = 99u;
    s.temp_c = 25;
    s.state = st_active;

    if (add_safe(100u, 200u) != 300u) return 1;
    if (always_valid(50u) != 60u) return 2;
    if (check_state(st_active, buf, 2) != 27u) return 3;
    if (bump_sample(&s, 10) != 35) return 4;

    /* 1. Invalid enum discriminant must trigger FMX_TRAP_AUDIT (4). */
    g_code = 0;
    if (setjmp(g_env) == 0) {
        (void)check_state(st_bad, buf, 2);
        return 10;
    }
    if (g_code != FMX_TRAP_AUDIT || g_code != 4) return 11;

    /* 2. Null slice pointer with len > 0 must trigger FMX_TRAP_AUDIT (4). */
    g_code = 0;
    if (setjmp(g_env) == 0) {
        (void)check_state(st_idle, NULL, 2);
        return 12;
    }
    if (g_code != FMX_TRAP_AUDIT || g_code != 4) return 13;

    /* 3. Null inout struct pointer must trigger FMX_TRAP_AUDIT (4). */
    g_code = 0;
    if (setjmp(g_env) == 0) {
        (void)bump_sample(NULL, 5);
        return 14;
    }
    if (g_code != FMX_TRAP_AUDIT || g_code != 4) return 15;

    /* 4. Violated where requires must trigger FMX_TRAP_AUDIT (4). */
    g_code = 0;
    if (setjmp(g_env) == 0) {
        (void)add_safe(1001u, 1u);
        return 16;
    }
    if (g_code != FMX_TRAP_AUDIT || g_code != 4) return 17;

    return 0;
}
"#,
        )
        .unwrap();

        let host_bin = tmp_dir.join("host_audit");
        let compile = Command::new(gcc)
            .args([
                "-std=c99",
                "-pedantic",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                &format!("-I{}", tmp_dir.display()),
                host_c.to_str().unwrap(),
                "-o",
                host_bin.to_str().unwrap(),
            ])
            .output()
            .expect("compile host_audit");
        assert!(
            compile.status.success(),
            "gcc compile host_audit failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(&host_bin).output().expect("run host_audit");
        assert!(
            run.status.success(),
            "host_audit runtime failed with code {:?}",
            run.status.code()
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
