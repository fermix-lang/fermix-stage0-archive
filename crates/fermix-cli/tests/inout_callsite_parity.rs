use std::path::PathBuf;
use std::process::Command;

#[test]
fn stage0_inout_callsite_strict_checks_parity() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let fermix_bin = PathBuf::from(env!("CARGO_BIN_EXE_fermix"));

    let tmp_dir =
        std::env::temp_dir().join(format!("fermix_inout_parity_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let cases: &[(&str, &str, &str)] = &[
        (
            "missing_inout_direct",
            "module t;\nfn bump(inout v: i64) { v += 1; }\nfn main() -> i32 { var x: i64 = 1; bump(x); return 0; }\n",
            "E1007",
        ),
        (
            "missing_inout_second_arg",
            "module t;\nfn add_to(d: i64, inout v: i64) { v += d; }\nfn main() -> i32 { var x: i64 = 1; add_to(2, x); return 0; }\n",
            "E1007",
        ),
        (
            "unexpected_inout",
            "module t;\nfn read_v(v: i64) -> i64 { return v; }\nfn main() -> i32 { var x: i64 = 1; let _ = read_v(inout x); return 0; }\n",
            "E1007",
        ),
        (
            "missing_inout_generic",
            "module t;\nfn reset_g[T](inout a: T, b: T) { a = b; }\nfn main() -> i32 { var x: i64 = 1; reset_g.[i64](x, 2); return 0; }\n",
            "E1007",
        ),
        (
            "missing_inout_extern",
            "module t;\nextern \"C\" fn c_bump(inout v: i64) using (FFI);\nfn f() using (FFI) { var x: i64 = 1; c_bump(x); }\nfn main() -> i32 { return 0; }\n",
            "E1007",
        ),
        (
            "non_place_literal_inout",
            "module t;\nfn bump(inout v: i64) { v += 1; }\nfn main() -> i32 { bump(inout 42); return 0; }\n",
            "E1008",
        ),
        (
            "non_place_expr_inout",
            "module t;\nfn bump(inout v: i64) { v += 1; }\nfn main() -> i32 { var x: i64 = 1; bump(inout x + 1); return 0; }\n",
            "E1008",
        ),
        (
            "immutable_let_inout",
            "module t;\nfn bump(inout v: i64) { v += 1; }\nfn main() -> i32 { let c: i64 = 1; bump(inout c); return 0; }\n",
            "E1008",
        ),
    ];

    for (name, src, expected_code) in cases {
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
            "case `{name}` unexpectedly passed Stage-0 check:\n{combined}"
        );
        assert!(
            combined.contains(expected_code),
            "case `{name}` expected `{expected_code}`, got:\n{combined}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
