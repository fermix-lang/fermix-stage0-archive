//! End-to-end Stage-0 verification for Phase 2.1 (`--profile=freestanding`) and
//! Phase 2.4 (`--c-std=c23|c99|c89`), plus slice `FMX_RESTRICT` and fixed-stride
//! window bounds-check elimination (`while pos + N <= buf.len`).

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_tmp_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("fermix_fs_cstd_{tag}_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn find_gcc() -> Option<&'static str> {
    if Command::new("gcc")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some("gcc");
    }
    None
}

fn extract_c_fn_body(c_src: &str, fn_name: &str) -> String {
    let needle = format!("{fn_name}(");
    let mut search_from = 0usize;
    while let Some(rel) = c_src[search_from..].find(&needle) {
        let start = search_from + rel;
        let line_start = c_src[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if let Some(brace_rel) = c_src[start..].find('{') {
            let semi_rel = c_src[start..].find(';');
            if semi_rel.map(|s| s < brace_rel).unwrap_or(false) {
                search_from = start + needle.len();
                continue;
            }
            let brace_idx = start + brace_rel;
            let mut depth = 0i32;
            for (i, ch) in c_src[brace_idx..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return c_src[line_start..=brace_idx + i].to_string();
                        }
                    }
                    _ => {}
                }
            }
        }
        break;
    }
    panic!("function `{fn_name}` definition not found in generated C");
}

#[test]
fn stage0_freestanding_c23_c99_c89_restrict_window_and_fmx_trap() {
    let fermix_bin = PathBuf::from(env!("CARGO_BIN_EXE_fermix"));
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture = workspace_root.join("bootstrap/stage1/tests/test_freestanding_c_std.fmx");
    assert!(fixture.exists(), "missing fixture: {}", fixture.display());

    let tmp_dir = unique_tmp_dir("stage0");

    let modes: &[(&str, &[&str])] = &[
        ("fs_c23", &["--profile=freestanding", "--c-std=c23"]),
        ("fs_c99", &["--freestanding", "--c-std=c99"]),
        ("fs_c89", &["--profile", "freestanding", "--c-std", "c89"]),
        ("hosted_c89", &["--profile=hosted", "--c-std=c89"]),
    ];

    for (prefix, flags) in modes {
        let out_prefix = tmp_dir.join(prefix);
        let mut cmd = Command::new(&fermix_bin);
        cmd.current_dir(&workspace_root).arg("emit").arg("--lib");
        for f in *flags {
            cmd.arg(f);
        }
        cmd.arg(&fixture).arg(&out_prefix);
        let res = cmd.output().expect("run fermix emit");
        assert!(
            res.status.success(),
            "fermix emit failed for {prefix}:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }

    // Static audit on freestanding C and H files.
    for prefix in ["fs_c23", "fs_c99", "fs_c89"] {
        let c_text = std::fs::read_to_string(tmp_dir.join(format!("{prefix}.c"))).unwrap();
        let h_text = std::fs::read_to_string(tmp_dir.join(format!("{prefix}.h"))).unwrap();
        for banned in ["<stdio.h>", "<stdlib.h>", "<string.h>", "fprintf", "abort"] {
            assert!(
                !c_text.contains(banned),
                "{prefix}.c unexpectedly contains hosted libc reference `{banned}`"
            );
            assert!(
                !h_text.contains(banned),
                "{prefix}.h unexpectedly contains hosted libc reference `{banned}`"
            );
        }
        assert!(
            c_text.contains("const uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len"),
            "{prefix}.c missing FMX_RESTRICT on read-only slice param"
        );
        assert!(
            c_text.contains("uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len"),
            "{prefix}.c missing FMX_RESTRICT on mutable slice param"
        );
        for win_fn in ["window_sum_4", "xor_window_4"] {
            let body = extract_c_fn_body(&c_text, win_fn);
            assert!(
                !body.contains("FMX_TRAP_OOB") && !body.contains("fmx_idx_check"),
                "{prefix}.c `{win_fn}` retained bounds trap inside window loop:\n{body}"
            );
        }
    }

    // Compiler gates & runtime FMX_TRAP override test (when gcc is available).
    if let Some(gcc) = find_gcc() {
        let compile_gates: &[(&str, &[&str])] = &[
            (
                "fs_c23",
                &[
                    "-std=c23",
                    "-O2",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                ],
            ),
            (
                "fs_c99",
                &[
                    "-std=c99",
                    "-pedantic",
                    "-O2",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                ],
            ),
            (
                "fs_c89",
                &[
                    "-std=c89",
                    "-pedantic",
                    "-O2",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                ],
            ),
            (
                "hosted_c89",
                &[
                    "-std=c89",
                    "-pedantic",
                    "-O2",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                ],
            ),
        ];

        for (prefix, cflags) in compile_gates {
            let c_path = tmp_dir.join(format!("{prefix}.c"));
            let o_path = tmp_dir.join(format!("{prefix}.o"));
            let out = Command::new(gcc)
                .args(*cflags)
                .arg(&c_path)
                .arg("-o")
                .arg(&o_path)
                .output()
                .expect("run gcc");
            assert!(
                out.status.success(),
                "gcc gate `{prefix}` failed:\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // Runtime C89 host test verifying FMX_TRAP(code) override for OOB (1) and CONTRACT (2).
        let host_c = tmp_dir.join("host_trap_test.c");
        std::fs::write(
            &host_c,
            r#"#include <setjmp.h>
#include <stddef.h>
#include <stdint.h>

static jmp_buf g_trap_env;
static int g_last_trap_code = 0;

#define FMX_TRAP(code) do { g_last_trap_code = (int)(code); longjmp(g_trap_env, 1); } while (0)

#include "fs_c89.c"

int main(void) {
    uint8_t buf[8] = {1, 2, 3, 4, 10, 20, 30, 40};
    if (classify_frame(0) != 10u) return 1;
    if (classify_frame(1) != 20u) return 2;
    if (classify_frame(9) != 30u) return 3;
    if (zeroed_header_sum() != 12u) return 4;
    if (window_sum_4(buf, 8) != 110u) return 5;
    xor_window_4(buf, 8, 0xFFu);
    if (buf[0] != 0xFEu || buf[7] != (uint8_t)(40u ^ 0xFFu)) return 6;
    if (checked_add(10u, 20u) != 30u) return 7;
    if (read_byte_checked(buf, 8, 0) != 0xFEu) return 8;

    g_last_trap_code = 0;
    if (setjmp(g_trap_env) == 0) {
        (void)read_byte_checked(buf, 8, 8);
        return 9;
    }
    if (g_last_trap_code != FMX_TRAP_OOB || g_last_trap_code != 1) return 10;

    g_last_trap_code = 0;
    if (setjmp(g_trap_env) == 0) {
        (void)checked_add(1000u, 1u);
        return 11;
    }
    if (g_last_trap_code != FMX_TRAP_CONTRACT || g_last_trap_code != 2) return 12;

    return 0;
}
"#,
        )
        .unwrap();

        let host_bin = tmp_dir.join("host_trap_test");
        let build = Command::new(gcc)
            .args([
                "-std=c89",
                "-pedantic",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-I",
                tmp_dir.to_str().unwrap(),
                host_c.to_str().unwrap(),
                "-o",
                host_bin.to_str().unwrap(),
            ])
            .output()
            .expect("compile host_trap_test");
        assert!(
            build.status.success(),
            "host_trap_test compile failed:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = Command::new(&host_bin)
            .output()
            .expect("run host_trap_test");
        assert!(
            run.status.success(),
            "host_trap_test failed with exit {:?}",
            run.status.code()
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn stage0_abi_v1_rc_freestanding_trap_symbol_and_ilp32_lp64_layouts() {
    let fermix = env!("CARGO_BIN_EXE_fermix");
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture = workspace_root.join("bootstrap/stage1/tests/test_abi_v1_rc_contracts.fmx");
    assert!(fixture.is_file(), "missing fixture {}", fixture.display());

    let tmp_dir =
        std::env::temp_dir().join(format!("fermix_abi_v1_rc_stage0_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Verify `export-h --profile=freestanding` across C89, C99, C23.
    for std_name in ["c89", "c99", "c23"] {
        let h_path = tmp_dir.join(format!("abi_rc_export_{std_name}.h"));
        let res = Command::new(fermix)
            .args([
                "export-h",
                "--profile=freestanding",
                &format!("--c-std={std_name}"),
                fixture.to_str().unwrap(),
                "-o",
                h_path.to_str().unwrap(),
            ])
            .output()
            .expect("run fermix export-h");
        assert!(
            res.status.success(),
            "export-h --profile=freestanding --c-std={std_name} failed:\n{}",
            String::from_utf8_lossy(&res.stderr)
        );
        let h_text = std::fs::read_to_string(&h_path).unwrap();
        for banned in ["<stdio.h>", "<stdlib.h>", "<string.h>", "fprintf", "abort"] {
            assert!(
                !h_text.contains(banned),
                "export-h {std_name} leaked hosted libc token `{banned}`"
            );
        }
        for required in [
            "void fermix_trap(uint32_t trap_code);",
            "#define FMX_TRAP_OOB 1",
            "#define FMX_TRAP_CONTRACT 2",
            "#define FMX_TRAP_UNREACHABLE 3",
            "#define FMX_TRAP_AUDIT 4",
            "#define FMX_TRAP_ARITH 5",
            "size_t offset;",
            "ptrdiff_t delta;",
            "const uint8_t * FMX_RESTRICT data_ptr, size_t data_len",
            "uint8_t * FMX_RESTRICT data_ptr, size_t data_len",
        ] {
            assert!(
                h_text.contains(required),
                "export-h {std_name} missing `{required}`:\n{h_text}"
            );
        }
    }

    // 2. Verify `bindgen-rust` uses `usize`/`isize` (never hardcoded u64/i64 for pointer-width types).
    let rs_path = tmp_dir.join("abi_rc_bindings.rs");
    let br = Command::new(fermix)
        .args([
            "bindgen-rust",
            fixture.to_str().unwrap(),
            "-o",
            rs_path.to_str().unwrap(),
        ])
        .output()
        .expect("run fermix bindgen-rust");
    assert!(
        br.status.success(),
        "bindgen-rust failed:\n{}",
        String::from_utf8_lossy(&br.stderr)
    );
    let rs_text = std::fs::read_to_string(&rs_path).unwrap();
    for required in ["pub offset: usize", "pub delta: isize", "data_len: usize"] {
        assert!(
            rs_text.contains(required),
            "bindgen-rust missing `{required}`:\n{rs_text}"
        );
    }

    // 3. Emit `--lib --profile=freestanding` for C99 & C23.
    for std_name in ["c99", "c23"] {
        let prefix = tmp_dir.join(format!("abi_rc_lib_{std_name}"));
        let res = Command::new(fermix)
            .args([
                "emit",
                "--lib",
                "--profile=freestanding",
                &format!("--c-std={std_name}"),
                fixture.to_str().unwrap(),
                prefix.to_str().unwrap(),
            ])
            .output()
            .expect("run fermix emit --lib");
        assert!(
            res.status.success(),
            "emit --lib --profile=freestanding --c-std={std_name} failed:\n{}",
            String::from_utf8_lossy(&res.stderr)
        );
    }

    if let Some(gcc) = find_gcc() {
        // 4. Link-time pluggable `void fermix_trap(uint32_t trap_code)` test:
        //    Compile `abi_rc_lib_c99.c` as a standalone freestanding object WITHOUT macro override,
        //    then link against a C host defining `void fermix_trap(uint32_t trap_code)`.
        let lib_c99 = tmp_dir.join("abi_rc_lib_c99.c");
        let lib_o99 = tmp_dir.join("abi_rc_lib_c99.o");
        let c99_obj = Command::new(gcc)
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
                lib_c99.to_str().unwrap(),
                "-o",
                lib_o99.to_str().unwrap(),
            ])
            .output()
            .expect("compile freestanding c99 object");
        assert!(
            c99_obj.status.success(),
            "freestanding c99 object compile failed:\n{}",
            String::from_utf8_lossy(&c99_obj.stderr)
        );

        let link_host_c = tmp_dir.join("host_link_trap.c");
        std::fs::write(
            &link_host_c,
            r#"#include <setjmp.h>
#include <stddef.h>
#include <stdint.h>
#include "abi_rc_lib_c99.h"

static jmp_buf g_env;
static uint32_t g_trap_code = 0u;

void fermix_trap(uint32_t trap_code) {
    g_trap_code = trap_code;
    longjmp(g_env, 1);
}

int main(void) {
    uint8_t buf[4] = {10u, 20u, 30u, 40u};
    PtrWidthSpan span = { 4u, -2, 1u };
    FixedLayoutFrame frame = { 100u, 2u, 3u, 4u, true, {1u, 2u, 3u, 4u} };

    if (abi_slice_sum(buf, 4u) != 100u) return 1;
    if (abi_slice_xor(buf, 4u, 0xFFu) != 4u) return 2;
    if (buf[0] != (uint8_t)(10u ^ 0xFFu)) return 3;
    if (abi_bump_span(&span, 8u) != AbiStatus_Ok || span.offset != 12u || span.count != 2u) return 4;
    if (abi_frame_lane_sum(frame) != 120u) return 5;
    if (abi_contract_guard(50u) != 100u) return 6;

    /* Trigger link-time fermix_trap(FMX_TRAP_OOB = 1) */
    g_trap_code = 0u;
    if (setjmp(g_env) == 0) {
        (void)abi_checked_index(buf, 4u, 9u);
        return 10;
    }
    if (g_trap_code != (uint32_t)FMX_TRAP_OOB || g_trap_code != 1u) return 11;

    /* Trigger link-time fermix_trap(FMX_TRAP_CONTRACT = 2) */
    g_trap_code = 0u;
    if (setjmp(g_env) == 0) {
        (void)abi_contract_guard(101u);
        return 12;
    }
    if (g_trap_code != (uint32_t)FMX_TRAP_CONTRACT || g_trap_code != 2u) return 13;

    return 0;
}
"#,
        )
        .unwrap();

        let link_bin = tmp_dir.join("host_link_trap");
        let link_res = Command::new(gcc)
            .args([
                "-std=c99",
                "-pedantic",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-I",
                tmp_dir.to_str().unwrap(),
                link_host_c.to_str().unwrap(),
                lib_o99.to_str().unwrap(),
                "-o",
                link_bin.to_str().unwrap(),
            ])
            .output()
            .expect("link host_link_trap");
        assert!(
            link_res.status.success(),
            "host_link_trap link failed:\n{}",
            String::from_utf8_lossy(&link_res.stderr)
        );
        let run_res = Command::new(&link_bin)
            .output()
            .expect("run host_link_trap");
        assert!(
            run_res.status.success(),
            "host_link_trap failed with exit {:?}",
            run_res.status.code()
        );

        // 5. Cross-width ILP32 & LP64 compile-time layout assertions (C99 & C23 freestanding).
        let layout_c = tmp_dir.join("abi_width_asserts.c");
        std::fs::write(
            &layout_c,
            r#"#include "abi_rc_export_c99.h"

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define FMX_SA(cond, msg) _Static_assert((cond), msg)
#else
#define FMX_SA_JOIN2(a, b) a##b
#define FMX_SA_JOIN(a, b) FMX_SA_JOIN2(a, b)
#define FMX_SA(cond, msg) typedef char FMX_SA_JOIN(fmx_sa_, __LINE__)[(cond) ? 1 : -1]
#endif

FMX_SA(sizeof(int8_t) == 1 && sizeof(uint8_t) == 1, "8-bit width");
FMX_SA(sizeof(int16_t) == 2 && sizeof(uint16_t) == 2, "16-bit width");
FMX_SA(sizeof(int32_t) == 4 && sizeof(uint32_t) == 4, "32-bit width");
FMX_SA(sizeof(int64_t) == 8 && sizeof(uint64_t) == 8, "64-bit width");
FMX_SA(sizeof(float) == 4 && sizeof(double) == 8, "float width");
FMX_SA(sizeof(bool) == 1, "bool width");
FMX_SA(sizeof(size_t) == sizeof(void *), "size_t == void*");
FMX_SA(sizeof(ptrdiff_t) == sizeof(void *), "ptrdiff_t == void*");

/* Pure fixed-width struct is layout-invariant across ILP32 & LP64. */
FMX_SA(sizeof(FixedLayoutFrame) == 32, "FixedLayoutFrame size == 32");
FMX_SA(offsetof(FixedLayoutFrame, ts_ns) == 0, "ts_ns offset");
FMX_SA(offsetof(FixedLayoutFrame, seq) == 8, "seq offset");
FMX_SA(offsetof(FixedLayoutFrame, flags) == 12, "flags offset");
FMX_SA(offsetof(FixedLayoutFrame, tag) == 14, "tag offset");
FMX_SA(offsetof(FixedLayoutFrame, active) == 15, "active offset");
FMX_SA(offsetof(FixedLayoutFrame, lanes) == 16, "lanes offset");

/* Pointer-width struct scales cleanly between ILP32 (12B) and LP64 (24B). */
FMX_SA(
    (sizeof(void *) == 4 && sizeof(PtrWidthSpan) == 12 &&
     offsetof(PtrWidthSpan, delta) == 4 && offsetof(PtrWidthSpan, count) == 8) ||
    (sizeof(void *) == 8 && sizeof(PtrWidthSpan) == 24 &&
     offsetof(PtrWidthSpan, delta) == 8 && offsetof(PtrWidthSpan, count) == 16),
    "PtrWidthSpan ILP32/LP64 layout"
);

/* Verify freestanding trap signature matches canonical ABI v1.0 RC. */
typedef void (*fmx_trap_fn_t)(uint32_t);
FMX_SA(sizeof(fmx_trap_fn_t) == sizeof(void *), "trap fn ptr");
"#,
        )
        .unwrap();

        for (tag, flags) in [
            (
                "lp64_c99",
                &[
                    "-std=c99",
                    "-pedantic",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                ][..],
            ),
            (
                "lp64_c23",
                &[
                    "-std=c23",
                    "-ffreestanding",
                    "-fno-builtin",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-c",
                ][..],
            ),
        ] {
            let obj = tmp_dir.join(format!("abi_width_{tag}.o"));
            let out = Command::new(gcc)
                .args(flags)
                .args(["-I", tmp_dir.to_str().unwrap()])
                .arg(&layout_c)
                .args(["-o", obj.to_str().unwrap()])
                .output()
                .expect("compile layout_c");
            assert!(
                out.status.success(),
                "ABI width gate `{tag}` failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // Also compile with `-m32` (real ILP32 freestanding) if supported by the host GCC.
        let m32_obj = tmp_dir.join("abi_width_ilp32_c23.o");
        let m32_probe = Command::new(gcc)
            .args([
                "-m32",
                "-std=c23",
                "-ffreestanding",
                "-fno-builtin",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-I",
                tmp_dir.to_str().unwrap(),
                "-c",
                layout_c.to_str().unwrap(),
                "-o",
                m32_obj.to_str().unwrap(),
            ])
            .output();
        if let Ok(out) = m32_probe {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.contains("unrecognized command-line option")
                && !stderr.contains("gnu/stubs-32.h")
                && !stderr.contains("cannot find")
            {
                assert!(
                    out.status.success(),
                    "ILP32 (-m32) ABI width gate failed:\n{stderr}"
                );
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
