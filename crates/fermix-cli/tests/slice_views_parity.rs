use std::path::PathBuf;
use std::process::Command;

fn extract_c_fn_body<'a>(c_text: &'a str, fn_name: &str) -> &'a str {
    let marker = format!(" {fn_name}(");
    let mut search_from = 0usize;
    while let Some(rel) = c_text[search_from..].find(&marker) {
        let start = search_from + rel;
        let after_paren = match c_text[start..].find(')') {
            Some(p) => start + p + 1,
            None => break,
        };
        let rest = c_text[after_paren..].trim_start();
        if rest.starts_with('{') {
            let brace = after_paren + (c_text[after_paren..].len() - rest.len());
            let mut depth = 0usize;
            for (r, ch) in c_text[brace..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return &c_text[start..=brace + r];
                        }
                    }
                    _ => {}
                }
            }
            panic!("Unterminated function body for `{fn_name}`");
        }
        search_from = after_paren;
    }
    panic!("Could not find function definition `{fn_name}` in emitted C");
}

fn find_c_compiler() -> Option<String> {
    if let Some(cc) = std::env::var("CC").ok().filter(|c| !c.is_empty()) {
        return Some(cc);
    }
    for cand in ["gcc", "clang"] {
        if Command::new(cand)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(cand.to_string());
        }
    }
    None
}

#[test]
fn stage0_slice_views_c23_abi_bounds_elim_and_e1008_parity() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let fermix_bin = PathBuf::from(env!("CARGO_BIN_EXE_fermix"));
    let fixture = workspace_root.join("bootstrap/stage1/tests/test_slice_views.fmx");
    assert!(fixture.is_file(), "missing fixture: {}", fixture.display());

    let tmp_dir =
        std::env::temp_dir().join(format!("fermix_slice_views_parity_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Stage-0 check must pass cleanly.
    let check_out = Command::new(&fermix_bin)
        .current_dir(workspace_root)
        .args(["check", fixture.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "Stage-0 check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&check_out.stdout),
        String::from_utf8_lossy(&check_out.stderr)
    );

    // 2. Stage-0 export-h must emit (const T *ptr, size_t len) / (T *ptr, size_t len).
    let header_path = tmp_dir.join("slice_views_stage0.h");
    let exp_out = Command::new(&fermix_bin)
        .current_dir(workspace_root)
        .args([
            "export-h",
            fixture.to_str().unwrap(),
            "-o",
            header_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        exp_out.status.success(),
        "Stage-0 export-h failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&exp_out.stdout),
        String::from_utf8_lossy(&exp_out.stderr)
    );
    let h_text = std::fs::read_to_string(&header_path).unwrap();
    for sig in [
        "uint8_t xor_checksum(const uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len);",
        "void transform_xor_inplace(uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len, uint8_t mask);",
        "uint32_t parse_frame_hdr(const uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len);",
        "uint8_t read_at_proven(const uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len, size_t idx);",
        "uint32_t sum_u16_slice(const uint16_t * FMX_RESTRICT vals_ptr, size_t vals_len);",
        "uint8_t read_at_unchecked_dynamic(const uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len, size_t idx);",
        "uint8_t scale_and_sum(uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len, uint8_t mask);",
    ] {
        assert!(
            h_text.contains(sig),
            "Stage-0 export-h missing signature `{sig}`:\n{h_text}"
        );
    }

    // 3. Stage-0 --emit-c audit: zero-copy + static bounds-check elimination.
    let c_path = tmp_dir.join("slice_views_stage0.c");
    let emit_out = Command::new(&fermix_bin)
        .current_dir(workspace_root)
        .args(["build", "--emit-c", fixture.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        emit_out.status.success(),
        "Stage-0 --emit-c failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit_out.stdout),
        String::from_utf8_lossy(&emit_out.stderr)
    );
    let c_text = String::from_utf8_lossy(&emit_out.stdout).into_owned();
    std::fs::write(&c_path, &c_text).unwrap();

    for fn_name in [
        "xor_checksum",
        "transform_xor_inplace",
        "parse_frame_hdr",
        "read_at_proven",
        "sum_u16_slice",
    ] {
        let body = extract_c_fn_body(&c_text, fn_name);
        assert!(
            !body.contains("slice index out of bounds"),
            "Stage-0 proven function `{fn_name}` unexpectedly retained bounds trap:\n{body}"
        );
        for banned in ["memcpy(", "malloc(", "calloc("] {
            assert!(
                !body.contains(banned),
                "Stage-0 zero-copy function `{fn_name}` unexpectedly called `{banned}`:\n{body}"
            );
        }
    }

    let dyn_body = extract_c_fn_body(&c_text, "read_at_unchecked_dynamic");
    assert_eq!(
        dyn_body.matches("slice index out of bounds").count(),
        1,
        "Stage-0 unproven dynamic function expected 1 bounds trap:\n{dyn_body}"
    );

    // 4. Compile and run C23 host calling Stage-0 emitted C via export-h header under ASan+UBSan.
    if let Some(cc) = find_c_compiler() {
        let host_c = tmp_dir.join("host.c");
        std::fs::write(
            &host_c,
            r#"#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include "slice_views_stage0.h"

int main(void) {
    const uint8_t ro_frame[4] = {0x12u, 0x34u, 0x56u, 0x78u};
    if (parse_frame_hdr(ro_frame, sizeof(ro_frame)) != 0x12345678u) return 1;
    if (xor_checksum(ro_frame, sizeof(ro_frame)) != 0x08u) return 2;
    if (read_at_proven(ro_frame, sizeof(ro_frame), 2u) != 0x56u) return 3;
    if (read_at_unchecked_dynamic(ro_frame, sizeof(ro_frame), 3u) != 0x78u) return 4;

    uint8_t mut_buf[4] = {0x12u, 0x34u, 0x56u, 0x78u};
    transform_xor_inplace(mut_buf, sizeof(mut_buf), 0xFFu);
    if (mut_buf[0] != 0xEDu || mut_buf[1] != 0xCBu || mut_buf[2] != 0xA9u || mut_buf[3] != 0x87u) return 5;
    if (scale_and_sum(mut_buf, sizeof(mut_buf), 0xFFu) != 0x08u) return 6;
    if (mut_buf[0] != 0x12u || mut_buf[3] != 0x78u) return 7;

    const uint16_t u16_vals[4] = {10u, 20u, 300u, 65000u};
    if (sum_u16_slice(u16_vals, 4u) != 65330u) return 8;
    return 0;
}
"#,
        )
        .unwrap();

        let lib_obj = tmp_dir.join("slice_views_stage0.o");
        let host_bin = tmp_dir.join(if cfg!(windows) { "host.exe" } else { "host" });
        let san_flags: &[&str] = if cfg!(windows) {
            &[]
        } else {
            &["-fsanitize=address,undefined", "-fno-omit-frame-pointer"]
        };

        let mut c1 = Command::new(&cc);
        c1.args([
            "-std=c23",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-Dmain=fermix_test_main",
        ])
        .args(san_flags)
        .args([
            "-c",
            c_path.to_str().unwrap(),
            "-o",
            lib_obj.to_str().unwrap(),
        ]);
        let o1 = c1.output().unwrap();
        assert!(
            o1.status.success(),
            "Failed compiling Stage-0 slice C:\n{}",
            String::from_utf8_lossy(&o1.stderr)
        );

        let mut c2 = Command::new(&cc);
        c2.args(["-std=c23", "-O2", "-Wall", "-Wextra", "-Werror", "-I"])
            .arg(tmp_dir.to_str().unwrap())
            .args(san_flags)
            .args([
                host_c.to_str().unwrap(),
                lib_obj.to_str().unwrap(),
                "-o",
                host_bin.to_str().unwrap(),
            ]);
        let o2 = c2.output().unwrap();
        assert!(
            o2.status.success(),
            "Failed linking Stage-0 slice C23 host:\n{}",
            String::from_utf8_lossy(&o2.stderr)
        );

        let run_out = Command::new(&host_bin).output().unwrap();
        assert!(
            run_out.status.success(),
            "Stage-0 slice C23 host failed (rc={:?}):\nstdout: {}\nstderr: {}",
            run_out.status.code(),
            String::from_utf8_lossy(&run_out.stdout),
            String::from_utf8_lossy(&run_out.stderr)
        );
    }

    // 5. Negative E1008 parity: mutating an element of a read-only [u8] slice must be rejected.
    let neg_cases = [
        (
            "slice_ro_const_idx_mutate",
            "module s1;\nfn bad(buf: [u8]) where requires(buf.len >= 1) { buf[0] = 1; }\n",
        ),
        (
            "slice_ro_dyn_idx_mutate",
            "module s2;\nfn bad(buf: [u8], i: usize) where requires(i < buf.len) { buf[i] = 1; }\n",
        ),
    ];
    for (name, src) in neg_cases {
        let fmx_path = tmp_dir.join(format!("{name}.fmx"));
        std::fs::write(&fmx_path, src).unwrap();
        let out = Command::new(&fermix_bin)
            .current_dir(workspace_root)
            .args(["check", fmx_path.to_str().unwrap()])
            .output()
            .unwrap();
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success(),
            "negative case `{name}` unexpectedly passed Stage-0 check:\n{combined}"
        );
        assert!(
            combined.contains("E1008"),
            "negative case `{name}` expected E1008, got:\n{combined}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
