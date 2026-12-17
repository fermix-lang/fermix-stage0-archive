use std::path::PathBuf;
use std::process::Command;

#[test]
fn resilient_struct_array_field_codegen_and_bounds_check() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let fermix_bin = PathBuf::from(env!("CARGO_BIN_EXE_fermix"));

    let tmp_dir =
        std::env::temp_dir().join(format!("fermix_resilient_arr_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let src = r#"module resilient_arr_test;

pub resilient struct RingState {
    slots: [i64; 4],
    head: i64,
}

export "C" fn ring_set(inout r: RingState, idx: i64, val: i64) {
    r.slots[idx] = val;
}

export "C" fn ring_get(inout r: RingState, idx: i64) -> i64 {
    return r.slots[idx];
}
"#;
    let fmx_path = tmp_dir.join("ring.fmx");
    std::fs::write(&fmx_path, src).unwrap();

    // 1. Check emits C23 with proper resilient cast + bounds check (no `float` mis-inference)
    let emit_out = Command::new(&fermix_bin)
        .current_dir(workspace_root)
        .args(["build", "--lib", "--emit-c", fmx_path.to_str().unwrap()])
        .output()
        .expect("run fermix --emit-c");
    assert!(
        emit_out.status.success(),
        "emit-c failed: {}",
        String::from_utf8_lossy(&emit_out.stderr)
    );
    let c_code = String::from_utf8_lossy(&emit_out.stdout);
    assert!(
        c_code.contains("((fermix_resilient_impl_RingState *)(r))->slots[(size_t)(idx)] = val;"),
        "expected resilient array store cast, got:\n{c_code}"
    );
    assert!(
        c_code.contains("((const fermix_resilient_impl_RingState *)(r))->slots[(size_t)(idx)]"),
        "expected resilient array load cast, got:\n{c_code}"
    );
    assert!(
        c_code.contains(
            "if (FMX_UNLIKELY((size_t)(idx) >= (size_t)4u)) { FMX_TRAP_MSG(FMX_TRAP_OOB, \"array index out of bounds\"); }"
        ),
        "expected bounds check on resilient struct array field, got:\n{c_code}"
    );
    assert!(
        !c_code.contains("float _t"),
        "resilient array field load must not fall back to float:\n{c_code}"
    );

    // 2. Compile to actual shared library with strict C23 compiler
    let so_path = tmp_dir.join("libring.so");
    let build_out = Command::new(&fermix_bin)
        .current_dir(workspace_root)
        .args([
            "build",
            "--lib",
            fmx_path.to_str().unwrap(),
            "-o",
            so_path.to_str().unwrap(),
        ])
        .output()
        .expect("run fermix build --lib");
    assert!(
        build_out.status.success(),
        "build --lib failed: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    assert!(so_path.exists());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
