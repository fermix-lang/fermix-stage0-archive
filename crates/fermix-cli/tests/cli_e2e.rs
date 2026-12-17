use std::path::{Path, PathBuf};
use std::process::Command;

fn fermix_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fermix")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn fermix_cmd() -> Command {
    let mut cmd = Command::new(fermix_bin());
    cmd.current_dir(workspace_root());
    cmd
}

#[test]
fn enum_match_check_run_test() {
    let chk = fermix_cmd()
        .args(["check", "examples/enum_match.fmx"])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", "examples/enum_match.fmx"])
        .output()
        .expect("run fermix run");
    assert!(
        run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("circle_area=75"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("rect_area=42"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("point_area=0"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("curved=true"),
        "unexpected stdout: {stdout}"
    );

    let tst = fermix_cmd()
        .args(["test", "examples/enum_match.fmx"])
        .output()
        .expect("run fermix test");
    assert!(
        tst.status.success(),
        "test failed: {}",
        String::from_utf8_lossy(&tst.stderr)
    );
    let t_stdout = String::from_utf8_lossy(&tst.stdout);
    assert!(
        t_stdout.contains("[PASS] test_shapes"),
        "unexpected test stdout: {t_stdout}"
    );
}

#[test]
fn error_handling_check_run_test() {
    let chk = fermix_cmd()
        .args(["check", "examples/error_handling.fmx"])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", "examples/error_handling.fmx"])
        .output()
        .expect("run fermix run");
    assert!(
        run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("ok_val=50"), "unexpected stdout: {stdout}");
    assert!(
        stdout.contains("err_val=-99"),
        "unexpected stdout: {stdout}"
    );

    let tst = fermix_cmd()
        .args(["test", "examples/error_handling.fmx"])
        .output()
        .expect("run fermix test");
    assert!(
        tst.status.success(),
        "test failed: {}",
        String::from_utf8_lossy(&tst.stderr)
    );
    let t_stdout = String::from_utf8_lossy(&tst.stdout);
    assert!(
        t_stdout.contains("[PASS] test_errors"),
        "unexpected test stdout: {t_stdout}"
    );
}

#[test]
fn interface_dispatch_check_run_test() {
    let chk = fermix_cmd()
        .args(["check", "examples/interface_dispatch.fmx"])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", "examples/interface_dispatch.fmx"])
        .output()
        .expect("run fermix run");
    assert!(
        run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("square_area_x2=72"),
        "unexpected stdout: {stdout}"
    );
    assert!(
        stdout.contains("rect_area_x3=108"),
        "unexpected stdout: {stdout}"
    );

    let tst = fermix_cmd()
        .args(["test", "examples/interface_dispatch.fmx"])
        .output()
        .expect("run fermix test");
    assert!(
        tst.status.success(),
        "test failed: {}",
        String::from_utf8_lossy(&tst.stderr)
    );
    let t_stdout = String::from_utf8_lossy(&tst.stdout);
    assert!(
        t_stdout.contains("[PASS] test_dispatch"),
        "unexpected test stdout: {t_stdout}"
    );
}

#[test]
fn non_exhaustive_match_fails_with_e3005() {
    let tmp = std::env::temp_dir().join("fermix_cli_test_e3005.fmx");
    std::fs::write(
        &tmp,
        r#"
enum Color {
    Red,
    Green,
    Blue,
}

fn code(c: Color) -> i32 {
    return match c {
        Color.Red => 1,
        Color.Green => 2,
    };
}
"#,
    )
    .expect("write temp fermix");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp);

    assert!(
        !chk.status.success(),
        "expected non-exhaustive match to fail"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );
    assert!(
        combined.contains("E3005"),
        "expected E3005 diagnostic, got: {combined}"
    );
}

#[test]
fn missing_interface_method_fails_with_e3006() {
    let tmp = std::env::temp_dir().join("fermix_cli_test_e3006.fmx");
    std::fs::write(
        &tmp,
        r#"
interface Measurable {
    fn area(self: Self) -> i64;
    fn perimeter(self: Self) -> i64;
}

frozen struct Box2D {
    w: i64,
    h: i64,
}

impl Measurable for Box2D {
    fn area(self: Box2D) -> i64 {
        return self.w * self.h;
    }
}
"#,
    )
    .expect("write temp fermix");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp);

    assert!(
        !chk.status.success(),
        "expected missing interface method to fail"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );
    assert!(
        combined.contains("E3006"),
        "expected E3006 diagnostic, got: {combined}"
    );
}

#[test]
fn resilient_export_h_and_bindgen_rust() {
    let chk = fermix_cmd()
        .args(["check", "examples/resilient_export.fmx"])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );

    let out_h = fermix_cmd()
        .args(["export-h", "examples/resilient_export.fmx"])
        .output()
        .expect("run fermix export-h");
    assert!(
        out_h.status.success(),
        "export-h failed: {}",
        String::from_utf8_lossy(&out_h.stderr)
    );
    let header = String::from_utf8_lossy(&out_h.stdout);
    assert!(header.contains("Money"), "header missing Money: {header}");
    assert!(
        header.contains("Account"),
        "header missing Account: {header}"
    );
    assert!(
        header.contains("money_add"),
        "header missing money_add: {header}"
    );
    assert!(
        header.contains("account_deposit"),
        "header missing account_deposit: {header}"
    );

    let out_rs = fermix_cmd()
        .args(["bindgen-rust", "examples/resilient_export.fmx"])
        .output()
        .expect("run fermix bindgen-rust");
    assert!(
        out_rs.status.success(),
        "bindgen-rust failed: {}",
        String::from_utf8_lossy(&out_rs.stderr)
    );
    let rs = String::from_utf8_lossy(&out_rs.stdout);
    assert!(rs.contains("pub struct Money"), "rs missing Money: {rs}");
    assert!(
        rs.contains("pub struct Account"),
        "rs missing Account: {rs}"
    );
    assert!(
        rs.contains("pub fn money_add"),
        "rs missing money_add: {rs}"
    );
    assert!(
        rs.contains("pub fn account_deposit"),
        "rs missing account_deposit: {rs}"
    );
}

#[test]
fn v02_examples_check_and_emit_c_drop_schedule() {
    for ex in [
        "examples/drop_raii.fmx",
        "examples/subscript_yield.fmx",
        "examples/static_contracts.fmx",
        "examples/generic_bounds.fmx",
    ] {
        let chk = fermix_cmd()
            .args(["check", ex])
            .output()
            .expect("run fermix check");
        assert!(
            chk.status.success(),
            "fermix check {ex} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&chk.stdout),
            String::from_utf8_lossy(&chk.stderr)
        );
    }

    let emit = fermix_cmd()
        .args(["build", "--emit-c", "examples/drop_raii.fmx"])
        .output()
        .expect("run fermix build --emit-c");
    assert!(
        emit.status.success(),
        "emit-c failed: {}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let c_src = String::from_utf8_lossy(&emit.stdout);
    let main_src = c_src
        .split("int main(")
        .nth(1)
        .expect("generated C23 should contain main");
    assert!(
        main_src.contains("fermix_local___impl_Drop_Guard_drop(g2);")
            && main_src.contains("fermix_local___impl_Drop_Guard_drop(g1);"),
        "expected deterministic LIFO Drop calls in generated C23 main:\n{main_src}"
    );
    let idx_g2 = main_src
        .find("fermix_local___impl_Drop_Guard_drop(g2);")
        .unwrap();
    let idx_g1 = main_src
        .find("fermix_local___impl_Drop_Guard_drop(g1);")
        .unwrap();
    assert!(
        idx_g2 < idx_g1,
        "expected LIFO drop order (g2 before g1) in main"
    );

    for ex in [
        "examples/subscript_yield.fmx",
        "examples/static_contracts.fmx",
        "examples/generic_bounds.fmx",
    ] {
        let emit_ex = fermix_cmd()
            .args(["build", "--emit-c", ex])
            .output()
            .expect("run fermix build --emit-c");
        assert!(
            emit_ex.status.success(),
            "fermix build --emit-c {ex} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&emit_ex.stdout),
            String::from_utf8_lossy(&emit_ex.stderr)
        );
    }
}

#[test]
fn v02_cli_rejects_uninstantiated_generic_bound_violation_with_e3008() {
    let tmp = std::env::temp_dir().join("fermix_cli_v02_e3008.fmx");
    std::fs::write(
        &tmp,
        r#"
module bad_generic;

interface Measurable {
    fn measure(self: Self) -> i64;
}

fn broken_uninstantiated[T](item: T) -> i64
    where T: Measurable
{
    return item.missing_method();
}

fn main() -> i32 {
    return 0;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp);

    assert!(!chk.status.success(), "expected E3008 failure");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );
    assert!(
        combined.contains("E3008"),
        "expected E3008 diagnostic before monomorphization, got: {combined}"
    );
}

#[test]
fn v02_cli_rejects_unproven_static_requires_must_use_and_bad_yield() {
    let tmp = std::env::temp_dir().join("fermix_cli_v02_negatives.fmx");
    std::fs::write(
        &tmp,
        r#"
module bad_v02;

@must_use
fn pos_only(x: i64) -> i64
    where static requires x > 0
{
    return x;
}

fn caller(n: i64) -> i64 {
    pos_only(n);
    yield n;
    return n;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp);

    assert!(!chk.status.success(), "expected v0.2 checks to fail");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );
    assert!(
        combined.contains("E3007"),
        "expected E3007 for unproven static requires, got: {combined}"
    );
    assert!(
        combined.contains("E2005"),
        "expected E2005 for discarded @must_use call, got: {combined}"
    );
    assert!(
        combined.contains("E1009"),
        "expected E1009 for yield outside subscript, got: {combined}"
    );
}

#[test]
fn self_host_primitives_check_run_test() {
    let example = workspace_root().join("examples/self_host_primitives.fmx");

    let chk = fermix_cmd()
        .args(["check", example.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", example.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    assert!(
        run.status.success(),
        "run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(
        stdout,
        "arr_sum=130\nwhile_sum=8\nstrlen=13\nstage=fermix-stage1\n"
    );

    let tst = fermix_cmd()
        .args(["test", example.to_str().unwrap()])
        .output()
        .expect("run fermix test");
    assert!(
        tst.status.success(),
        "test failed: stdout={} stderr={}",
        String::from_utf8_lossy(&tst.stdout),
        String::from_utf8_lossy(&tst.stderr)
    );
    let tst_out = String::from_utf8_lossy(&tst.stdout);
    assert!(
        tst_out.contains("[PASS] test_self_host_primitives"),
        "expected test_self_host_primitives to pass, got: {tst_out}"
    );
}

#[test]
fn break_continue_outside_loop_fails_with_e1010() {
    let tmp = std::env::temp_dir().join("fermix_cli_bad_loop_ctrl.fmx");
    std::fs::write(
        &tmp,
        r#"
module bad_loop_ctrl;

fn main() -> i32 {
    break;
    continue;
    return 0;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp);

    assert!(!chk.status.success(), "expected E1010 failure");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );
    assert!(
        combined.contains("E1010"),
        "expected E1010 diagnostic for break/continue outside loop, got: {combined}"
    );
}

#[test]
fn scoped_unsafe_example_and_diagnostics_e2e() {
    let example = workspace_root().join("examples").join("scoped_unsafe.fmx");
    let run = fermix_cmd()
        .args(["run", example.to_str().unwrap()])
        .output()
        .expect("run scoped_unsafe.fmx");
    assert!(
        run.status.success(),
        "scoped_unsafe.fmx failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let bad_file =
        std::env::temp_dir().join(format!("fermix_cli_bad_unsafe_{}.fmx", std::process::id()));
    std::fs::write(
        &bad_file,
        r#"
fn main() -> i32 {
    raw {
        let a: i64 = 1;
    }
    raw(Mem) {
        let b: i64 = 2;
    }
    return 0;
}
"#,
    )
    .expect("write bad_unsafe file");

    let chk = fermix_cmd()
        .args(["check", bad_file.to_str().unwrap()])
        .output()
        .expect("check bad_unsafe");
    let _ = std::fs::remove_file(&bad_file);

    assert!(!chk.status.success(), "expected E2006/E2007 failure");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );
    assert!(
        combined.contains("E2006") && combined.contains("E2007"),
        "expected both E2006 and E2007 diagnostics, got: {combined}"
    );
}

#[test]
fn global_content_addressed_cache_hit_and_cli_commands() {
    let cache_dir =
        std::env::temp_dir().join(format!("fermix_cli_cache_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache_dir);

    let example = workspace_root().join("examples").join("hello.fmx");
    let out1 = cache_dir.join("out1.bin");
    let out2 = cache_dir.join("out2.bin");

    // First build populates the global cache.
    let b1 = fermix_cmd()
        .env("FERMIX_CACHE_DIR", &cache_dir)
        .args([
            "build",
            example.to_str().unwrap(),
            "-o",
            out1.to_str().unwrap(),
        ])
        .output()
        .expect("first build");
    assert!(
        b1.status.success(),
        "first build failed: {}",
        String::from_utf8_lossy(&b1.stderr)
    );

    // Second build with identical source hits the global cache.
    let b2 = fermix_cmd()
        .env("FERMIX_CACHE_DIR", &cache_dir)
        .args([
            "build",
            example.to_str().unwrap(),
            "-o",
            out2.to_str().unwrap(),
        ])
        .output()
        .expect("second build");
    assert!(
        b2.status.success(),
        "second build failed: {}",
        String::from_utf8_lossy(&b2.stderr)
    );
    let b2_out = String::from_utf8_lossy(&b2.stdout);
    assert!(
        b2_out.contains("(cached "),
        "expected cache hit message on second build, got: {b2_out}"
    );

    // `fermix cache status` and `fermix cache clean` succeed.
    let status = fermix_cmd()
        .env("FERMIX_CACHE_DIR", &cache_dir)
        .args(["cache", "status"])
        .output()
        .expect("cache status");
    assert!(status.status.success());
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("entries:"), "got: {status_out}");

    let clean = fermix_cmd()
        .env("FERMIX_CACHE_DIR", &cache_dir)
        .args(["cache", "clean"])
        .output()
        .expect("cache clean");
    assert!(clean.status.success());

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn stage1_self_hosting_fixed_point_bootstrap() {
    let work = std::env::temp_dir().join(format!("fermix_stage1_boot_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("create bootstrap work dir");

    let exe_ext = if cfg!(target_os = "windows") {
        ".exe"
    } else {
        ""
    };
    let stage1_src = workspace_root()
        .join("bootstrap")
        .join("stage1")
        .join("fermix1.fmx");
    let cache_dir = work.join("cache");
    let stage1_bin = work.join(format!("stage1{exe_ext}"));
    let stage2_c = work.join("stage2.c");
    let stage2_bin = work.join(format!("stage2{exe_ext}"));
    let stage3_c = work.join("stage3.c");

    // Step 1: Stage-0 (Rust) compiles fermix1.fmx -> stage1
    let b1 = fermix_cmd()
        .env("FERMIX_CACHE_DIR", &cache_dir)
        .args([
            "build",
            "--std",
            stage1_src.to_str().unwrap(),
            "-o",
            stage1_bin.to_str().unwrap(),
        ])
        .output()
        .expect("stage0 build stage1");
    assert!(
        b1.status.success(),
        "stage0 failed to build stage1: {}",
        String::from_utf8_lossy(&b1.stderr)
    );

    // Step 2: Stage-1 compiles fermix1.fmx -> stage2.c
    let s1 = Command::new(&stage1_bin)
        .args([stage1_src.to_str().unwrap(), stage2_c.to_str().unwrap()])
        .output()
        .expect("run stage1");
    assert!(
        s1.status.success(),
        "stage1 failed: {}",
        String::from_utf8_lossy(&s1.stderr)
    );

    // Step 3: Compile stage2.c + libfermix_std.a -> stage2
    let mut std_lib = None;
    let runtime_root = cache_dir.join("runtime");
    if let Ok(entries) = std::fs::read_dir(&runtime_root) {
        for entry in entries.flatten() {
            let cand = entry.path().join("libfermix_std.a");
            if cand.is_file() {
                std_lib = Some(cand);
                break;
            }
        }
    }
    let std_lib = std_lib.expect("cached libfermix_std.a not found");
    let cc = std::env::var("CC").unwrap_or_else(|_| "gcc".to_string());
    let b2 = Command::new(&cc)
        .args([
            "-std=c23",
            "-O2",
            "-Wall",
            "-Wextra",
            stage2_c.to_str().unwrap(),
            std_lib.to_str().unwrap(),
            "-o",
            stage2_bin.to_str().unwrap(),
        ])
        .output()
        .expect("compile stage2.c");
    assert!(
        b2.status.success(),
        "C compiler failed on stage2.c: {}",
        String::from_utf8_lossy(&b2.stderr)
    );

    // Step 4: Stage-2 compiles fermix1.fmx -> stage3.c
    let s2 = Command::new(&stage2_bin)
        .args([stage1_src.to_str().unwrap(), stage3_c.to_str().unwrap()])
        .output()
        .expect("run stage2");
    assert!(
        s2.status.success(),
        "stage2 failed: {}",
        String::from_utf8_lossy(&s2.stderr)
    );

    // Step 5: Fixed-point proof: stage2.c == stage3.c byte-for-byte!
    let bytes2 = std::fs::read(&stage2_c).expect("read stage2.c");
    let bytes3 = std::fs::read(&stage3_c).expect("read stage3.c");
    assert!(!bytes2.is_empty(), "stage2.c must not be empty");
    assert_eq!(
        bytes2, bytes3,
        "self-hosting fixed point violated: stage2.c != stage3.c"
    );

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn p1_conditional_sink_move_drop_flags_e2e() {
    let tmp = std::env::temp_dir().join(format!(
        "fermix_cli_p1_cond_sink_{}.fmx",
        std::process::id()
    ));
    std::fs::write(
        &tmp,
        r#"
module p1_cond_sink;

frozen struct Guard {
    pub id: i64,
}

impl Drop for Guard {
    fn drop(sink self: Guard) {
        @print("drop_guard", self.id);
    }
}

fn acquire(id: i64) -> Guard {
    return Guard.{ id: id };
}

fn consume(sink g: Guard) -> i64 {
    @print("consumed", g.id);
    return g.id;
}

fn run_case(flag: bool, id: i64) -> i64 {
    let g: Guard = acquire(id);
    if flag {
        let moved: i64 = consume(sink g);
        @print("after_consume", moved);
    }
    @print("before_exit", id);
    return 0;
}

fn main() -> i32 {
    run_case(true, 101);
    run_case(false, 202);
    return 0;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    // flag == true: Guard(101) is dropped inside consume(), NOT double-dropped at run_case exit.
    // flag == false: Guard(202) is NOT consumed, dropped once at run_case exit.
    assert_eq!(
        stdout.matches("drop_guard=101").count(),
        1,
        "Guard(101) must drop exactly once:\n{stdout}"
    );
    assert_eq!(
        stdout.matches("drop_guard=202").count(),
        1,
        "Guard(202) must drop exactly once:\n{stdout}"
    );
    let expected = "\
consumed=101
drop_guard=101
after_consume=101
before_exit=101
before_exit=202
drop_guard=202
";
    assert_eq!(stdout, expected, "unexpected drop sequence:\n{stdout}");
}

#[test]
fn p1_nested_struct_recursive_drop_glue_lifo_e2e() {
    let tmp = std::env::temp_dir().join(format!(
        "fermix_cli_p1_nested_drop_{}.fmx",
        std::process::id()
    ));
    std::fs::write(
        &tmp,
        r#"
module p1_nested_drop;

frozen struct Guard {
    pub id: i64,
}

impl Drop for Guard {
    fn drop(sink self: Guard) {
        @print("drop_guard", self.id);
    }
}

frozen struct Wrapper {
    pub g1: Guard,
    pub g2: Guard,
}

fn acquire(id: i64) -> Guard {
    return Guard.{ id: id };
}

fn main() -> i32 {
    let w: Wrapper = Wrapper.{
        g1: acquire(10),
        g2: acquire(20),
    };
    @print("w_g1", w.g1.id);
    @print("w_g2", w.g2.id);
    return 0;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    let expected = "\
w_g1=10
w_g2=20
drop_guard=20
drop_guard=10
";
    assert_eq!(
        stdout, expected,
        "expected LIFO nested drop (g2 then g1):\n{stdout}"
    );
}

#[test]
fn p1_subscript_yield_inout_mutable_projection_e2e() {
    let tmp = std::env::temp_dir().join(format!(
        "fermix_cli_p1_subscript_inout_{}.fmx",
        std::process::id()
    ));
    std::fs::write(
        &tmp,
        r#"
module p1_subscript_inout;

frozen struct Pair {
    pub a: i64,
    pub b: i64,
}

subscript pick(inout p: Pair, first: bool) -> inout i64 {
    if first {
        yield inout p.a;
    } else {
        yield inout p.b;
    }
}

fn main() -> i32 {
    var p: Pair = Pair.{ a: 1, b: 2 };
    pick(inout p, true) = 99;
    pick(inout p, false) = 77;
    @print("a", p.a);
    @print("b", p.b);
    return 0;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(stdout, "a=99\nb=77\n", "unexpected stdout:\n{stdout}");
}

#[test]
fn p1_bitwise_and_shift_ops_e2e() {
    let tmp = std::env::temp_dir().join("fermix_p1_bitwise_ops.fmx");
    std::fs::write(
        &tmp,
        r#"
fn main() -> i32 {
    let a: i64 = 12;
    let b: i64 = 10;
    let x_and: i64 = a & b;
    let x_or: i64 = a | b;
    let x_xor: i64 = a ^ b;
    let x_shl: i64 = 1 << 4;
    let x_shr: i64 = 32 >> 2;
    var acc: i64 = 15;
    acc &= 6;
    acc |= 8;
    acc ^= 3;
    acc <<= 1;
    acc >>= 2;
    @print("and", x_and);
    @print("or", x_or);
    @print("xor", x_xor);
    @print("shl", x_shl);
    @print("shr", x_shr);
    @print("acc", acc);
    return 0;
}
"#,
    )
    .expect("write temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    // 15 & 6 = 6; 6 | 8 = 14; 14 ^ 3 = 13; 13 << 1 = 26; 26 >> 2 = 6
    assert_eq!(
        stdout, "and=8\nor=14\nxor=6\nshl=16\nshr=8\nacc=6\n",
        "unexpected stdout:\n{stdout}"
    );
}

#[test]
fn adr11_syntax_unification_end_to_end_run() {
    let tmp = std::env::temp_dir().join(format!("fermix_cli_adr11_{}.fmx", std::process::id()));
    std::fs::write(
        &tmp,
        r#"
enum Shape {
    Circle(i64),
    Unit,
}

fn id[T](x: T) -> T {
    return x;
}

fn guarded(x: i64) -> i64 ! i64
    where requires x >= 0
{
    if x == 0 {
        fail 7;
    }
    return x;
}

fn raw_helper(v: i64) -> i64 using(Mem) {
    raw(Mem) {
        return v;
    }
}

fn main() -> i32 using(Mem) {
    let s1: Shape = Shape.Circle(10);
    let s2: Shape = Shape.Unit;
    let a: i64 = match s1 {
        Shape.Circle(r) => r,
        Shape.Unit => 0,
    };
    let b: i64 = match s2 {
        Shape.Circle(r) => r,
        Shape.Unit => 5,
    };
    let c: i64 = id.[i64](a + b);
    let d: i64 = guarded(0) catch e => e + 3;
    let e: i64 = raw_helper(c + d);
    if e == 25 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr11 e2e file");

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run adr11 e2e");
    let _ = std::fs::remove_file(&tmp);

    assert!(
        run.status.success(),
        "adr11 e2e failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn adr12_fwrapv_and_array_bounds_safety_e2e() {
    let pid = std::process::id();

    // 1. Deterministic two's-complement signed wrapping under `-fwrapv` + in-bounds array access.
    let ok_file = std::env::temp_dir().join(format!("fermix_cli_adr12_ok_{pid}.fmx"));
    std::fs::write(
        &ok_file,
        r#"
fn wrap_add(x: i64, y: i64) -> i64 {
    return x + y;
}

fn read_elem(idx: i64) -> i64 {
    var arr: [i64; 4] = @zeroed();
    arr[0] = 10;
    arr[1] = 20;
    arr[2] = 30;
    arr[3] = 40;
    return arr[idx];
}

fn main() -> i32 {
    let max_i64: i64 = 9223372036854775807;
    let wrapped: i64 = wrap_add(max_i64, 1);
    let v: i64 = read_elem(2);
    if wrapped < 0 && v == 30 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr12 ok file");

    let run_ok = fermix_cmd()
        .args(["run", ok_file.to_str().unwrap()])
        .output()
        .expect("run adr12 ok");
    let _ = std::fs::remove_file(&ok_file);
    assert!(
        run_ok.status.success(),
        "adr12 fwrapv/in-bounds run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_ok.stdout),
        String::from_utf8_lossy(&run_ok.stderr)
    );

    // 2. Out-of-bounds dynamic array indexing must trap at runtime.
    let oob_file = std::env::temp_dir().join(format!("fermix_cli_adr12_oob_{pid}.fmx"));
    std::fs::write(
        &oob_file,
        r#"
fn read_oob(idx: i64) -> i64 {
    var arr: [i64; 4] = @zeroed();
    arr[0] = 10;
    arr[1] = 20;
    arr[2] = 30;
    arr[3] = 40;
    return arr[idx];
}

fn main() -> i32 {
    let x: i64 = read_oob(4);
    if x == 0 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr12 oob file");

    let run_oob = fermix_cmd()
        .args(["run", oob_file.to_str().unwrap()])
        .output()
        .expect("run adr12 oob");
    let _ = std::fs::remove_file(&oob_file);
    assert!(
        !run_oob.status.success(),
        "expected out-of-bounds array access to trap, but exited cleanly"
    );
    let oob_stderr = String::from_utf8_lossy(&run_oob.stderr);
    assert!(
        oob_stderr.contains("FERMIX TRAP: array index out of bounds"),
        "expected array bounds trap message on stderr, got:\n{oob_stderr}"
    );
}

#[test]
fn cli_result_hot_cold_branch_hints_emitted_for_catch_try_and_fail() {
    let pid = std::process::id();
    let fmx_file = std::env::temp_dir().join(format!("fermix_cli_result_branch_opt_{pid}.fmx"));
    std::fs::write(
        &fmx_file,
        r#"
fn check_pos(x: i64) -> i64 ! i64 {
    if x <= 0 {
        fail 400;
    }
    return x * 2;
}

fn propagate(x: i64) -> i64 ! i64 {
    let v: i64 = check_pos(x)?;
    return v + 1;
}

fn main() -> i32 {
    let a: i64 = propagate(10) catch e => -e;
    let b: i64 = propagate(0) catch e => -e;
    if a == 21 && b == -400 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write result branch opt file");

    let emit = fermix_cmd()
        .args(["build", fmx_file.to_str().unwrap(), "--emit-c"])
        .output()
        .expect("emit C for result branch opt");
    assert!(
        emit.status.success(),
        "emit-c failed: {}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let c_src = String::from_utf8_lossy(&emit.stdout);
    assert!(
        c_src.contains("#define FMX_LIKELY(x)"),
        "expected FMX_LIKELY macro definition in emitted C23"
    );
    assert!(
        c_src.contains("#define FMX_UNLIKELY(x)"),
        "expected FMX_UNLIKELY macro definition in emitted C23"
    );
    assert!(
        c_src.contains("if (FMX_UNLIKELY("),
        "expected FMX_UNLIKELY on fail guard branch in emitted C23:\n{c_src}"
    );
    let likely_tag_count = c_src.matches("if (FMX_LIKELY((").count();
    assert!(
        likely_tag_count >= 3,
        "expected FMX_LIKELY directly on Result tag for `?` and both `catch` sites (got {likely_tag_count}):\n{c_src}"
    );
    assert!(
        !c_src.contains(").tag == 0u);"),
        "expected no detached bool temporary assignment for Result tag check:\n{c_src}"
    );

    let run = fermix_cmd()
        .args(["run", "--release", fmx_file.to_str().unwrap()])
        .output()
        .expect("run result branch opt");
    let _ = std::fs::remove_file(&fmx_file);
    assert!(
        run.status.success(),
        "release run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn adr12_scoped_parallel_structured_concurrency_e2e() {
    let pid = std::process::id();

    // 1. Positive: `fn main() -> i32 using(Spawn)` with scoped `parallel { ... }`
    // reading shared `let` and writing disjoint `var` bindings (both block-per-branch
    // and statement-per-branch forms).
    let ok_file = std::env::temp_dir().join(format!("fermix_cli_adr12_parallel_ok_{pid}.fmx"));
    std::fs::write(
        &ok_file,
        r#"
fn main() -> i32 using(Spawn) {
    let base: i64 = 10;
    var left: i64 = 0;
    var right: i64 = 0;
    parallel {
        {
            let t: i64 = base + 5;
            left = t * 2;
        }
        {
            let u: i64 = base * 3;
            right = u + 1;
        }
    }
    parallel {
        left += 4;
        right += 5;
    }
    if left == 34 && right == 36 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr12 parallel ok file");

    let run_ok = fermix_cmd()
        .args(["run", ok_file.to_str().unwrap()])
        .output()
        .expect("run adr12 parallel ok");
    let _ = std::fs::remove_file(&ok_file);
    assert!(
        run_ok.status.success(),
        "adr12 parallel ok run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_ok.stdout),
        String::from_utf8_lossy(&run_ok.stderr)
    );

    // 2. Negative 1: `parallel { ... }` without `using(Spawn)` fails check with E5002.
    let no_cap_file =
        std::env::temp_dir().join(format!("fermix_cli_adr12_parallel_nocap_{pid}.fmx"));
    std::fs::write(
        &no_cap_file,
        r#"
fn main() -> i32 {
    var a: i64 = 0;
    var b: i64 = 0;
    parallel {
        a = 1;
        b = 2;
    }
    return 0;
}
"#,
    )
    .expect("write adr12 parallel nocap file");

    let check_nocap = fermix_cmd()
        .args(["check", no_cap_file.to_str().unwrap()])
        .output()
        .expect("check adr12 parallel nocap");
    let _ = std::fs::remove_file(&no_cap_file);
    assert!(
        !check_nocap.status.success(),
        "expected parallel without using(Spawn) to fail check"
    );
    let nocap_out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&check_nocap.stdout),
        String::from_utf8_lossy(&check_nocap.stderr)
    );
    assert!(
        nocap_out.contains("E5002"),
        "expected E5002 missing Spawn capability diagnostic, got:\n{nocap_out}"
    );

    // 3. Negative 2: `parallel { ... }` with two branches mutating the same outer variable
    // fails check with E1003.
    let race_file = std::env::temp_dir().join(format!("fermix_cli_adr12_parallel_race_{pid}.fmx"));
    std::fs::write(
        &race_file,
        r#"
fn main() -> i32 using(Spawn) {
    var shared: i64 = 0;
    parallel {
        {
            shared = 1;
        }
        {
            shared = 2;
        }
    }
    return 0;
}
"#,
    )
    .expect("write adr12 parallel race file");

    let check_race = fermix_cmd()
        .args(["check", race_file.to_str().unwrap()])
        .output()
        .expect("check adr12 parallel race");
    let _ = std::fs::remove_file(&race_file);
    assert!(
        !check_race.status.success(),
        "expected parallel data race to fail check"
    );
    let race_out = format!(
        "{}\n{}",
        String::from_utf8_lossy(&check_race.stdout),
        String::from_utf8_lossy(&check_race.stderr)
    );
    assert!(
        race_out.contains("E1003"),
        "expected E1003 aliasing violation diagnostic for parallel write race, got:\n{race_out}"
    );
}

#[test]
fn adr12_slice_bounds_trap_and_static_elision_e2e() {
    let pid = std::process::id();

    // 1. Positive + static elision: `for i in 0..s.len { total += s[i]; }` elides the
    // slice bounds check, while dynamic `read_slice(s, idx)` retains the runtime guard.
    let ok_file = std::env::temp_dir().join(format!("fermix_cli_adr12_slice_ok_{pid}.fmx"));
    std::fs::write(
        &ok_file,
        r#"
fn sum_slice(s: [i64]) -> i64 {
    var total: i64 = 0;
    for i in 0..s.len {
        total += s[i];
    }
    return total;
}

fn read_slice(s: [i64], idx: i64) -> i64 {
    return s[idx];
}

fn main() -> i32 {
    var arr: [i64; 4] = @zeroed();
    arr[0] = 10;
    arr[1] = 20;
    arr[2] = 30;
    arr[3] = 40;
    let total: i64 = sum_slice(arr);
    let elem: i64 = read_slice(arr, 2);
    if total == 100 && elem == 30 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr12 slice ok file");

    let emit = fermix_cmd()
        .args(["build", ok_file.to_str().unwrap(), "--emit-c"])
        .output()
        .expect("emit C for slice bounds");
    assert!(
        emit.status.success(),
        "emit-c for slice ok failed: {}",
        String::from_utf8_lossy(&emit.stderr)
    );
    let c_src = String::from_utf8_lossy(&emit.stdout);
    // `sum_slice` elides the bounds check; `read_slice` keeps exactly 1 slice bounds trap.
    assert_eq!(
        c_src
            .matches("FMX_TRAP_MSG(FMX_TRAP_OOB, \"slice index out of bounds\")")
            .count(),
        1,
        "expected exactly 1 runtime slice bounds check (elided in sum_slice, retained in read_slice):\n{c_src}"
    );

    let run_ok = fermix_cmd()
        .args(["run", ok_file.to_str().unwrap()])
        .output()
        .expect("run adr12 slice ok");
    let _ = std::fs::remove_file(&ok_file);
    assert!(
        run_ok.status.success(),
        "adr12 slice ok run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&run_ok.stdout),
        String::from_utf8_lossy(&run_ok.stderr)
    );

    // 2. Upper out-of-bounds slice index traps deterministically at runtime.
    let oob_hi = std::env::temp_dir().join(format!("fermix_cli_adr12_slice_oob_hi_{pid}.fmx"));
    std::fs::write(
        &oob_hi,
        r#"
fn read_slice(s: [i64], idx: i64) -> i64 {
    return s[idx];
}

fn main() -> i32 {
    var arr: [i64; 4] = @zeroed();
    arr[0] = 10;
    let x: i64 = read_slice(arr, 4);
    if x == 0 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr12 slice oob hi file");

    let run_hi = fermix_cmd()
        .args(["run", oob_hi.to_str().unwrap()])
        .output()
        .expect("run adr12 slice oob hi");
    let _ = std::fs::remove_file(&oob_hi);
    assert!(
        !run_hi.status.success(),
        "expected upper OOB slice index to trap, but exited cleanly"
    );
    let hi_stderr = String::from_utf8_lossy(&run_hi.stderr);
    assert!(
        hi_stderr.contains("FERMIX TRAP: slice index out of bounds"),
        "expected slice bounds trap message on stderr, got:\n{hi_stderr}"
    );

    // 3. Negative out-of-bounds slice index traps deterministically at runtime.
    let oob_neg = std::env::temp_dir().join(format!("fermix_cli_adr12_slice_oob_neg_{pid}.fmx"));
    std::fs::write(
        &oob_neg,
        r#"
fn read_slice(s: [i64], idx: i64) -> i64 {
    return s[idx];
}

fn main() -> i32 {
    var arr: [i64; 4] = @zeroed();
    arr[0] = 10;
    let x: i64 = read_slice(arr, -1);
    if x == 0 {
        return 0;
    }
    return 1;
}
"#,
    )
    .expect("write adr12 slice oob neg file");

    let run_neg = fermix_cmd()
        .args(["run", oob_neg.to_str().unwrap()])
        .output()
        .expect("run adr12 slice oob neg");
    let _ = std::fs::remove_file(&oob_neg);
    assert!(
        !run_neg.status.success(),
        "expected negative OOB slice index to trap, but exited cleanly"
    );
    let neg_stderr = String::from_utf8_lossy(&run_neg.stderr);
    assert!(
        neg_stderr.contains("FERMIX TRAP: slice index out of bounds"),
        "expected slice bounds trap message on stderr for negative idx, got:\n{neg_stderr}"
    );
}

#[test]
fn compound_assign_struct_fields_and_indexing_runtime() {
    let pid = std::process::id();
    let test_file = std::env::temp_dir().join(format!("fermix_cli_compound_assign_{pid}.fmx"));
    std::fs::write(
        &test_file,
        r#"
frozen struct FrozenBucket {
    accepted: i64,
    bins: [i64; 4],
}

resilient struct ResilientBucket {
    accepted: i64,
    inner: FrozenBucket,
}

frozen struct FrozenInner {
    val: i64,
}

frozen struct FrozenOuter {
    inner: FrozenInner,
}

fn apply_all_ops_frozen_inout(inout b: FrozenBucket) -> i64 {
    b.accepted += 15;
    if b.accepted != 25 { return 1; }
    b.accepted -= 5;
    if b.accepted != 20 { return 2; }
    b.accepted *= 3;
    if b.accepted != 60 { return 3; }
    b.accepted /= 4;
    if b.accepted != 15 { return 4; }
    b.accepted %= 11;
    if b.accepted != 4 { return 5; }
    b.accepted |= 24;
    if b.accepted != 28 { return 6; }
    b.accepted &= 21;
    if b.accepted != 20 { return 7; }
    b.accepted ^= 15;
    if b.accepted != 27 { return 8; }
    b.accepted <<= 2;
    if b.accepted != 108 { return 9; }
    b.accepted >>= 1;
    if b.accepted != 54 { return 10; }
    return 0;
}

fn apply_all_ops_resilient_inout(inout r: ResilientBucket) -> i64 {
    r.accepted += 15;
    if r.accepted != 25 { return 11; }
    r.accepted -= 5;
    if r.accepted != 20 { return 12; }
    r.accepted *= 3;
    if r.accepted != 60 { return 13; }
    r.accepted /= 4;
    if r.accepted != 15 { return 14; }
    r.accepted %= 11;
    if r.accepted != 4 { return 15; }
    r.accepted |= 24;
    if r.accepted != 28 { return 16; }
    r.accepted &= 21;
    if r.accepted != 20 { return 17; }
    r.accepted ^= 15;
    if r.accepted != 27 { return 18; }
    r.accepted <<= 2;
    if r.accepted != 108 { return 19; }
    r.accepted >>= 1;
    if r.accepted != 54 { return 20; }

    // Nested frozen field inside resilient inout struct.
    r.inner.accepted += 7;
    if r.inner.accepted != 17 { return 21; }
    r.inner.accepted *= 2;
    if r.inner.accepted != 34 { return 22; }
    return 0;
}

fn apply_nested_frozen_inout(inout o: FrozenOuter) -> i64 {
    o.inner.val += 15;
    if o.inner.val != 25 { return 31; }
    o.inner.val -= 5;
    if o.inner.val != 20 { return 32; }
    o.inner.val *= 3;
    if o.inner.val != 60 { return 33; }
    o.inner.val /= 4;
    if o.inner.val != 15 { return 34; }
    o.inner.val %= 11;
    if o.inner.val != 4 { return 35; }
    o.inner.val |= 24;
    if o.inner.val != 28 { return 36; }
    o.inner.val &= 21;
    if o.inner.val != 20 { return 37; }
    o.inner.val ^= 15;
    if o.inner.val != 27 { return 38; }
    o.inner.val <<= 2;
    if o.inner.val != 108 { return 39; }
    o.inner.val >>= 1;
    if o.inner.val != 54 { return 40; }
    return 0;
}

fn apply_slice_ops(inout s: [i64], idx: i64) -> i64 {
    s[idx] += 15;
    if s[idx] != 25 { return 51; }
    s[idx] -= 5;
    if s[idx] != 20 { return 52; }
    s[idx] *= 3;
    if s[idx] != 60 { return 53; }
    s[idx] /= 4;
    if s[idx] != 15 { return 54; }
    s[idx] %= 11;
    if s[idx] != 4 { return 55; }
    s[idx] |= 24;
    if s[idx] != 28 { return 56; }
    s[idx] &= 21;
    if s[idx] != 20 { return 57; }
    s[idx] ^= 15;
    if s[idx] != 27 { return 58; }
    s[idx] <<= 2;
    if s[idx] != 108 { return 59; }
    s[idx] >>= 1;
    if s[idx] != 54 { return 60; }
    return 0;
}

fn next_idx(inout calls: i64) -> i64 {
    calls += 1;
    return 2;
}

fn main() -> i32 {
    // 1. inout frozen struct: all 10 compound ops.
    var fb: FrozenBucket = @zeroed();
    fb.accepted = 10;
    let rc1: i64 = apply_all_ops_frozen_inout(inout fb);
    if rc1 != 0 || fb.accepted != 54 { return 1; }

    // 2. Local var frozen struct: all 10 compound ops.
    var lfb: FrozenBucket = @zeroed();
    lfb.accepted = 10;
    lfb.accepted += 15;
    lfb.accepted -= 5;
    lfb.accepted *= 3;
    lfb.accepted /= 4;
    lfb.accepted %= 11;
    lfb.accepted |= 24;
    lfb.accepted &= 21;
    lfb.accepted ^= 15;
    lfb.accepted <<= 2;
    lfb.accepted >>= 1;
    if lfb.accepted != 54 { return 2; }

    // 3. Struct array field compound ops (`s.bins[i] op= ...`).
    lfb.bins[0] = 10;
    lfb.bins[0] += 15;
    lfb.bins[0] -= 5;
    lfb.bins[0] *= 3;
    lfb.bins[0] /= 4;
    lfb.bins[0] %= 11;
    lfb.bins[0] |= 24;
    lfb.bins[0] &= 21;
    lfb.bins[0] ^= 15;
    lfb.bins[0] <<= 2;
    lfb.bins[0] >>= 1;
    if lfb.bins[0] != 54 { return 3; }

    // 4. inout resilient struct (direct field + nested frozen field).
    var rb_inner: FrozenBucket = @zeroed();
    rb_inner.accepted = 10;
    var rb: ResilientBucket = ResilientBucket.{
        accepted: 10,
        inner: rb_inner,
    };
    let rc2: i64 = apply_all_ops_resilient_inout(inout rb);
    if rc2 != 0 || rb.accepted != 54 || rb.inner.accepted != 34 { return 4; }

    // 5. Local var resilient struct compound ops.
    rb.accepted += 6;
    rb.inner.accepted += 6;
    if rb.accepted != 60 || rb.inner.accepted != 40 { return 5; }

    // 6. Nested frozen struct fields (local var & inout).
    var fo: FrozenOuter = FrozenOuter.{
        inner: FrozenInner.{ val: 10 },
    };
    let rc3: i64 = apply_nested_frozen_inout(inout fo);
    if rc3 != 0 || fo.inner.val != 54 { return 6; }
    fo.inner.val += 6;
    fo.inner.val -= 10;
    if fo.inner.val != 50 { return 7; }

    // 7. Fixed-size array element compound ops + single index evaluation.
    var arr: [i64; 4] = @zeroed();
    arr[0] = 10;
    arr[1] = 20;
    arr[2] = 30;
    arr[3] = 40;
    arr[0] += 15;
    arr[0] -= 5;
    arr[0] *= 3;
    arr[0] /= 4;
    arr[0] %= 11;
    arr[0] |= 24;
    arr[0] &= 21;
    arr[0] ^= 15;
    arr[0] <<= 2;
    arr[0] >>= 1;
    if arr[0] != 54 { return 8; }

    var idx_calls: i64 = 0;
    arr[next_idx(inout idx_calls)] += 12;
    if idx_calls != 1 || arr[2] != 42 { return 9; }

    // 8. Slice element compound ops.
    var sarr: [i64; 4] = @zeroed();
    sarr[0] = 5;
    sarr[1] = 10;
    sarr[2] = 15;
    sarr[3] = 20;
    var sl: [i64] = sarr;
    let rc4: i64 = apply_slice_ops(inout sl, 1);
    if rc4 != 0 || sarr[1] != 54 { return 10; }

    return 0;
}
"#,
    )
    .expect("write compound_assign test file");

    let run = fermix_cmd()
        .args(["run", test_file.to_str().unwrap()])
        .output()
        .expect("run compound_assign test");
    let _ = std::fs::remove_file(&test_file);
    assert!(
        run.status.success(),
        "compound_assign runtime test failed (exit={:?}): stdout={} stderr={}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn array_literals_and_repeat_initializers_e2e() {
    let tmp =
        std::env::temp_dir().join(format!("fermix_cli_array_lits_{}.fmx", std::process::id()));
    std::fs::write(
        &tmp,
        r#"
module array_lits_test;

frozen struct Holder {
    pub vals: [i64; 3],
    pub flags: [bool; 4],
}

fn main() -> i32 {
    let k: [i64; 4] = [10, 20, 30, 40,];
    var w: [i64; 64] = [0; 64];
    let sevens: [i64; 16] = [7; 16];
    let bytes: [u8; 4] = [1, 2, 3, 4];
    let small: [i32; 3] = [9; 3];
    let flags: [bool; 4] = [true, false, true, false];
    let zeros_b: [bool; 4] = [false; 4];

    w[63] = 99;
    let h: Holder = Holder.{
        vals: [100, 200, 300],
        flags: [true; 4],
    };

    var sum_sevens: i64 = 0;
    for i in 0..16 {
        sum_sevens += sevens[i];
    }

    @print("k_sum", k[0] + k[1] + k[2] + k[3]);
    @print("w0", w[0]);
    @print("w63", w[63]);
    @print("sevens", sum_sevens);
    @print("bytes3", bytes[3] as i64);
    @print("small2", small[2] as i64);
    @print("h_vals1", h.vals[1]);
    if flags[0] && !flags[1] && !zeros_b[2] && h.flags[3] {
        @print("bools_ok", 1);
    } else {
        @print("bools_ok", 0);
    }
    return 0;
}
"#,
    )
    .expect("write array_lits temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    let expected = "\
k_sum=100
w0=0
w63=99
sevens=112
bytes3=4
small2=9
h_vals1=200
bools_ok=1
";
    assert_eq!(stdout, expected, "unexpected stdout:\n{stdout}");
}

#[test]
fn array_length_mismatch_compile_error() {
    let tmp_lit =
        std::env::temp_dir().join(format!("fermix_cli_arr_len_lit_{}.fmx", std::process::id()));
    std::fs::write(
        &tmp_lit,
        r#"
fn main() -> i32 {
    let a: [i64; 3] = [1, 2];
    return a[0] as i32;
}
"#,
    )
    .expect("write arr len lit file");

    let chk_lit = fermix_cmd()
        .args(["check", tmp_lit.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp_lit);
    assert!(
        !chk_lit.status.success(),
        "expected compile error for [i64; 3] = [1, 2], but check succeeded"
    );

    let tmp_rep =
        std::env::temp_dir().join(format!("fermix_cli_arr_len_rep_{}.fmx", std::process::id()));
    std::fs::write(
        &tmp_rep,
        r#"
fn main() -> i32 {
    let a: [i64; 3] = [0; 4];
    return a[0] as i32;
}
"#,
    )
    .expect("write arr len rep file");

    let chk_rep = fermix_cmd()
        .args(["check", tmp_rep.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    let _ = std::fs::remove_file(&tmp_rep);
    assert!(
        !chk_rep.status.success(),
        "expected compile error for [i64; 3] = [0; 4], but check succeeded"
    );
}

#[test]
fn string_path_import_resolution_and_dedup_e2e() {
    let root = std::env::temp_dir().join(format!("fermix_cli_str_import_{}", std::process::id()));
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("create temp dirs");

    let base_fmx = sub.join("base.fmx");
    let mid_fmx = sub.join("mid.fmx");
    let main_fmx = root.join("main.fmx");

    std::fs::write(
        &base_fmx,
        r#"
module demo.base;

pub fn base_val() -> i64 {
    return 40;
}
"#,
    )
    .expect("write base.fmx");

    std::fs::write(
        &mid_fmx,
        r#"
module demo.mid;

import "./base.fmx";

pub fn add_two() -> i64 {
    return base_val() + 2;
}
"#,
    )
    .expect("write mid.fmx");

    // Imports both mid.fmx and base.fmx directly to verify deduplication.
    std::fs::write(
        &main_fmx,
        r#"
module demo.main;

import "./sub/mid.fmx";
import "./sub/base.fmx";

fn main() -> i32 {
    let v: i64 = add_two() + base_val();
    @print("total", v);
    return 0;
}
"#,
    )
    .expect("write main.fmx");

    let chk = fermix_cmd()
        .args(["check", main_fmx.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", main_fmx.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(stdout, "total=82\n", "unexpected stdout:\n{stdout}");
}

#[test]
fn typed_fn_pointer_param_lowering_e2e() {
    let tmp = std::env::temp_dir().join(format!(
        "fermix_cli_fn_ptr_param_{}.fmx",
        std::process::id()
    ));
    std::fs::write(
        &tmp,
        r#"
module fn_ptr_param_test;

frozen struct Payload {
    pub id: i64,
}

fn worker_a(let p: Payload) -> unit {
    @print("a", p.id);
    return;
}

fn worker_b(let p: Payload) -> unit {
    @print("b", p.id);
    return;
}

fn ptrs_differ(p1: *void, p2: *void) -> i64 {
    if p1 != p2 {
        return 1;
    }
    return 0;
}

fn accept_workers(w1: fn(let Payload) -> unit, w2: fn(let Payload) -> unit) -> i64 {
    let r1: *void = w1 as *void;
    let r2: *void = w2 as *void;
    return ptrs_differ(r1, r2);
}

fn main() -> i32 {
    let ok: i64 = accept_workers(worker_a, worker_b);
    @print("fn_ptr_ok", ok);
    return 0;
}
"#,
    )
    .expect("write fn_ptr_param temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(stdout, "fn_ptr_ok=1\n", "unexpected stdout:\n{stdout}");
}

#[test]
fn short_circuit_and_or_prevents_oob_trap_e2e() {
    let tmp = std::env::temp_dir().join("fermix_cli_e2e_short_circuit.fmx");
    std::fs::write(
        &tmp,
        r#"
module sc_e2e;

fn check_and(buf: [i64], i: usize) -> i64 {
    if i < buf.len && buf[i] == 0 {
        return 1;
    }
    return 0;
}

fn check_or(buf: [i64], x: i64, bad: usize) -> i64 {
    if x == 0 || buf[bad] == 0 {
        return 1;
    }
    return 0;
}

fn main() -> i32 {
    let arr: [i64; 3] = [10, 20, 0];
    let a: i64 = check_and(arr, 3);
    let b: i64 = check_and(arr, 2);
    let c: i64 = check_or(arr, 0, 99);
    @print("sc", a + b * 10 + c * 100);
    return 0;
}
"#,
    )
    .expect("write short_circuit temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "sc=110\n");
}

#[test]
fn explicit_scalar_as_casts_e2e() {
    let tmp = std::env::temp_dir().join("fermix_cli_e2e_scalar_casts.fmx");
    std::fs::write(
        &tmp,
        r#"
module cast_e2e;

fn cast_u8_to_i64(b: u8) -> i64 {
    return b as i64;
}

fn cast_usize_to_i64(u: usize) -> i64 {
    return u as i64;
}

fn cast_i64_to_u8(v: i64) -> u8 {
    return v as u8;
}

fn cast_i64_to_u32(v: i64) -> u32 {
    return v as u32;
}

fn main() -> i32 {
    let a: i64 = cast_u8_to_i64(250);
    let b: i64 = cast_usize_to_i64(77);
    let c: u8 = cast_i64_to_u8(256 + 19);
    let d: u32 = cast_i64_to_u32(4294967296 + 55);
    @print("a", a);
    @print("b", b);
    @print("c", c as i64);
    @print("d", d as i64);
    return 0;
}
"#,
    )
    .expect("write scalar_casts temp file");

    let chk = fermix_cmd()
        .args(["check", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "a=250\nb=77\nc=19\nd=55\n"
    );
}

#[test]
fn catch_diverging_return_and_fail_e2e() {
    let tmp = std::env::temp_dir().join("fermix_cli_e2e_catch_diverge.fmx");
    std::fs::write(
        &tmp,
        r#"
module catch_div_e2e;

fn might_fail(x: i64) -> i64!i32 {
    if x < 0 {
        fail 42;
    }
    return x * 2;
}

fn handle_with_return(x: i64) -> i64 {
    let v: i64 = might_fail(x) catch e => {
        return -1 - (e as i64);
    };
    return v + 1;
}

fn handle_with_fail(x: i64) -> i64!i32 {
    let v: i64 = might_fail(x) catch e => {
        fail e + 10;
    };
    return v + 5;
}

fn main() -> i32 {
    let r1: i64 = handle_with_return(-1);
    let r2: i64 = handle_with_return(5);
    let r3: i64 = handle_with_fail(-1) catch e => e as i64;
    let r4: i64 = handle_with_fail(5) catch _ => -999;
    @print("r1", r1);
    @print("r2", r2);
    @print("r3", r3);
    @print("r4", r4);
    return 0;
}
"#,
    )
    .expect("write catch_diverge temp file");

    let run = fermix_cmd()
        .args(["run", tmp.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_file(&tmp);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "r1=-43\nr2=11\nr3=52\nr4=15\n"
    );
}

#[test]
fn resilient_struct_vwt_destroy_cascades_drop_asan_e2e() {
    let dir = std::env::temp_dir().join("fermix_cli_e2e_resilient_vwt_asan");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let fmx_path = dir.join("session_lib.fmx");
    std::fs::write(
        &fmx_path,
        r#"
module session_lib;

extern "C" fn malloc(size: usize) -> *void;
extern "C" fn free(ptr: *void) -> unit;

frozen struct SafeString {
    pub ptr: *void,
    pub len: usize,
}

impl Drop for SafeString {
    fn drop(sink self: SafeString) using (FFI) {
        raw(FFI) {
            free(self.ptr);
        }
    }
}

frozen struct VecI64 {
    pub data: *void,
    pub len: usize,
}

impl Drop for VecI64 {
    fn drop(sink self: VecI64) using (FFI) {
        raw(FFI) {
            free(self.data);
        }
    }
}

pub resilient struct Session {
    name: SafeString,
    items: VecI64,
}

export "C" fn session_init_buffers(inout s: Session) -> unit using (FFI) {
    raw(FFI) {
        let p1: *void = malloc(32);
        let p2: *void = malloc(64);
        s.name = SafeString.{ ptr: p1, len: 32 };
        s.items = VecI64.{ data: p2, len: 8 };
    }
    return;
}
"#,
    )
    .expect("write session_lib.fmx");

    let c_out = dir.join("session_lib.c");
    let emit = fermix_cmd()
        .args(["build", "--lib", "--emit-c", fmx_path.to_str().unwrap()])
        .output()
        .expect("run fermix build --lib --emit-c");
    assert!(
        emit.status.success(),
        "emit-c failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );

    let c_src = String::from_utf8_lossy(&emit.stdout).into_owned();
    std::fs::write(&c_out, &c_src).expect("write generated C");
    let vwt_sym = c_src
        .lines()
        .find_map(|line| {
            let marker = "FERMIX_EXPORT const FermixValueWitnessTable *";
            let rest = line.strip_prefix(marker)?;
            let name = rest.split('(').next()?;
            Some(name.to_string())
        })
        .expect("find exported VWT symbol in generated C");

    let so_path = dir.join("libsession_lib.so");
    let cc_so = std::process::Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-shared",
            "-fPIC",
            "-fsanitize=address,undefined",
            "-g",
            c_out.to_str().unwrap(),
            "-o",
            so_path.to_str().unwrap(),
        ])
        .output()
        .expect("compile .so with ASan");
    assert!(
        cc_so.status.success(),
        "gcc .so failed:\n{}",
        String::from_utf8_lossy(&cc_so.stderr)
    );

    let host_c = dir.join("host.c");
    std::fs::write(
        &host_c,
        format!(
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
extern void session_init_buffers(void *s);

int main(void) {{
    const FermixValueWitnessTable *vwt = {vwt_sym}();
    assert((vwt->flags & 1ULL) != 0);
    void *obj = aligned_alloc(vwt->align, vwt->stride);
    assert(obj != NULL);
    vwt->init_default(obj);
    session_init_buffers(obj);
    vwt->destroy(obj);
    free(obj);
    return 0;
}}
"#
        ),
    )
    .expect("write host.c");

    let host_exe = dir.join("host_asan");
    let cc_host = std::process::Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fsanitize=address,undefined",
            "-g",
            host_c.to_str().unwrap(),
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
        "gcc host failed:\n{}",
        String::from_utf8_lossy(&cc_host.stderr)
    );

    let run = std::process::Command::new(&host_exe)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run host_asan");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "ASan/LSan failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn inout_struct_field_and_array_writeback_asan_e2e() {
    let dir = std::env::temp_dir().join("fermix_cli_e2e_inout_writeback_asan");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let fmx_path = dir.join("spans_lib.fmx");
    std::fs::write(
        &fmx_path,
        r#"
module spans_lib;

extern "C" fn free(ptr: *void) -> unit;
extern "C" fn host_vec_push_i64(inout data: *void, inout len: usize, inout cap: usize, val: i64) -> unit;
extern "C" fn host_vec_get_i64(data: *void, idx: usize) -> i64;

frozen struct VecI64 {
    pub data: *void,
    pub len: usize,
    pub cap: usize,
}

impl Drop for VecI64 {
    fn drop(sink self: VecI64) using (FFI) {
        raw(FFI) {
            free(self.data);
        }
    }
}

fn vec_i64_push(inout v: VecI64, val: i64) -> unit using (FFI) {
    raw(FFI) {
        host_vec_push_i64(inout v.data, inout v.len, inout v.cap, val);
    }
    return;
}

fn bump_i64(inout x: i64, delta: i64) -> unit {
    x += delta;
    return;
}

frozen struct FrozenHolder {
    pub spans: VecI64,
}

pub resilient struct ResilientHolder {
    spans: VecI64,
}

export "C" fn test_frozen_and_array_inout() -> i64 using (FFI) {
    var holder: FrozenHolder = @zeroed();
    for i in 0..50 {
        vec_i64_push(inout holder.spans, i * 3 + 1);
    }
    if holder.spans.len != 50 {
        return -1;
    }
    var sum: i64 = 0;
    for i in 0..50 {
        let v: i64 = raw(FFI) { host_vec_get_i64(holder.spans.data, i as usize) };
        if v != i * 3 + 1 {
            return -2;
        }
        sum += v;
    }
    var counter: i64 = 20;
    bump_i64(inout counter, 7);
    if counter != 27 {
        return -3;
    }
    return sum + counter;
}

export "C" fn resilient_push_50(inout r: ResilientHolder) -> unit using (FFI) {
    for i in 0..50 {
        vec_i64_push(inout r.spans, i * 3 + 1);
    }
    return;
}

export "C" fn resilient_verify_50(inout r: ResilientHolder) -> i64 using (FFI) {
    if r.spans.len != 50 {
        return -1;
    }
    var sum: i64 = 0;
    for i in 0..50 {
        let v: i64 = raw(FFI) { host_vec_get_i64(r.spans.data, i as usize) };
        if v != i * 3 + 1 {
            return -2;
        }
        sum += v;
    }
    return sum;
}
"#,
    )
    .expect("write spans_lib.fmx");

    let c_out = dir.join("spans_lib.c");
    let emit = fermix_cmd()
        .args(["build", "--lib", "--emit-c", fmx_path.to_str().unwrap()])
        .output()
        .expect("run fermix build --lib --emit-c");
    assert!(
        emit.status.success(),
        "emit-c failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );

    let c_src = String::from_utf8_lossy(&emit.stdout).into_owned();
    std::fs::write(&c_out, &c_src).expect("write generated C");
    let vwt_sym = c_src
        .lines()
        .find_map(|line| {
            let marker = "FERMIX_EXPORT const FermixValueWitnessTable *";
            let rest = line.strip_prefix(marker)?;
            let name = rest.split('(').next()?;
            Some(name.to_string())
        })
        .expect("find exported VWT symbol");

    let host_c = dir.join("host.c");
    std::fs::write(
        &host_c,
        format!(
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

void host_vec_push_i64(void **data, size_t *len, size_t *cap, int64_t val) {{
    if (*len == *cap) {{
        size_t new_cap = *cap == 0 ? 4 : (*cap * 2);
        int64_t *new_buf = (int64_t *)realloc(*data, new_cap * sizeof(int64_t));
        assert(new_buf != NULL);
        *data = new_buf;
        *cap = new_cap;
    }}
    ((int64_t *)(*data))[*len] = val;
    *len += 1;
}}

int64_t host_vec_get_i64(void *data, size_t idx) {{
    return ((const int64_t *)data)[idx];
}}

extern const FermixValueWitnessTable *{vwt_sym}(void);
extern int64_t test_frozen_and_array_inout(void);
extern void resilient_push_50(void *r);
extern int64_t resilient_verify_50(void *r);

int main(void) {{
    // sum(i=0..49) (3*i + 1) = 3 * 1225 + 50 = 3725
    assert(test_frozen_and_array_inout() == 3725 + 27);

    const FermixValueWitnessTable *vwt = {vwt_sym}();
    void *obj = aligned_alloc(vwt->align, vwt->stride);
    assert(obj != NULL);
    vwt->init_default(obj);
    resilient_push_50(obj);
    assert(resilient_verify_50(obj) == 3725);
    vwt->destroy(obj);
    free(obj);
    return 0;
}}
"#
        ),
    )
    .expect("write host.c");

    let host_exe = dir.join("host_asan");
    let cc = std::process::Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fsanitize=address,undefined",
            "-g",
            c_out.to_str().unwrap(),
            host_c.to_str().unwrap(),
            "-o",
            host_exe.to_str().unwrap(),
        ])
        .output()
        .expect("compile host_asan");
    assert!(
        cc.status.success(),
        "gcc failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );

    let run = std::process::Command::new(&host_exe)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run host_asan");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "ASan/LSan failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn drop_local_move_and_overwrite_struct_field_asan_e2e() {
    let dir = std::env::temp_dir().join("fermix_cli_e2e_drop_move_overwrite_asan");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let fmx_path = dir.join("note_lib.fmx");
    std::fs::write(
        &fmx_path,
        r#"
module note_lib;

extern "C" fn malloc(size: usize) -> *void;
extern "C" fn free(ptr: *void) -> unit;
extern "C" fn memcpy(dst: *void, src: *u8, n: usize) -> *void;
extern "C" fn strlen(s: *u8) -> usize;

frozen struct SafeString {
    pub data: *void,
    pub len: usize,
    pub cap: usize,
}

impl Drop for SafeString {
    fn drop(sink self: SafeString) using (FFI) {
        raw(FFI) {
            free(self.data);
        }
    }
}

fn string_from_cstr(s: *u8) -> SafeString using (FFI) {
    let n: usize = raw(FFI) { strlen(s) };
    let buf: *void = raw(FFI) { malloc(n + 1) };
    raw(FFI) {
        memcpy(buf, s, n + 1);
    }
    return SafeString.{ data: buf, len: n, cap: n + 1 };
}

pub resilient struct DiagRecord {
    diag_note: SafeString,
}

frozen struct FrozenRecord {
    pub diag_note: SafeString,
}

export "C" fn set_initial_note(inout r: DiagRecord) -> unit using (FFI) {
    var note: SafeString = string_from_cstr("ok");
    r.diag_note = note;
    return;
}

export "C" fn overwrite_note(inout r: DiagRecord) -> usize using (FFI) {
    r.diag_note = string_from_cstr("updated");
    return r.diag_note.len;
}

export "C" fn test_frozen_move_and_overwrite() -> usize using (FFI) {
    var fr: FrozenRecord = @zeroed();
    var note: SafeString = string_from_cstr("ok");
    fr.diag_note = note;
    fr.diag_note = string_from_cstr("updated");
    return fr.diag_note.len;
}
"#,
    )
    .expect("write note_lib.fmx");

    let c_out = dir.join("note_lib.c");
    let emit = fermix_cmd()
        .args(["build", "--lib", "--emit-c", fmx_path.to_str().unwrap()])
        .output()
        .expect("run fermix build --lib --emit-c");
    assert!(
        emit.status.success(),
        "emit-c failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );

    let c_src = String::from_utf8_lossy(&emit.stdout).into_owned();
    std::fs::write(&c_out, &c_src).expect("write generated C");
    let vwt_sym = c_src
        .lines()
        .find_map(|line| {
            let marker = "FERMIX_EXPORT const FermixValueWitnessTable *";
            let rest = line.strip_prefix(marker)?;
            let name = rest.split('(').next()?;
            Some(name.to_string())
        })
        .expect("find exported VWT symbol");

    let host_c = dir.join("host.c");
    std::fs::write(
        &host_c,
        format!(
            r#"#include <assert.h>
#include <stddef.h>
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
extern void set_initial_note(void *r);
extern size_t overwrite_note(void *r);
extern size_t test_frozen_move_and_overwrite(void);

int main(void) {{
    const FermixValueWitnessTable *vwt = {vwt_sym}();
    void *r1 = aligned_alloc(vwt->align, vwt->stride);
    assert(r1 != NULL);
    vwt->init_default(r1);
    set_initial_note(r1);
    vwt->destroy(r1);
    free(r1);

    void *r2 = aligned_alloc(vwt->align, vwt->stride);
    assert(r2 != NULL);
    vwt->init_default(r2);
    set_initial_note(r2);
    assert(overwrite_note(r2) == 7);
    vwt->destroy(r2);
    free(r2);

    assert(test_frozen_move_and_overwrite() == 7);
    return 0;
}}
"#
        ),
    )
    .expect("write host.c");

    let host_exe = dir.join("host_asan");
    let cc = std::process::Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-fsanitize=address,undefined",
            "-g",
            c_out.to_str().unwrap(),
            host_c.to_str().unwrap(),
            "-o",
            host_exe.to_str().unwrap(),
        ])
        .output()
        .expect("compile host_asan");
    assert!(
        cc.status.success(),
        "gcc failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );

    let run = std::process::Command::new(&host_exe)
        .env("ASAN_OPTIONS", "detect_leaks=1")
        .output()
        .expect("run host_asan");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "ASan/LSan failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn enum_field_in_frozen_and_resilient_struct_e2e() {
    let dir = std::env::temp_dir().join("fermix_cli_e2e_enum_struct_fields");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let fmx_path = dir.join("status_lib.fmx");
    std::fs::write(
        &fmx_path,
        r#"
module status_lib;

pub frozen struct FrozenReport {
    pub code: i64,
    pub status: Status,
}

pub enum Status {
    Ok,
    Err,
}

pub resilient struct ResilientReport {
    pub status: Status,
    code: i64,
}

fn status_to_code(s: Status) -> i64 {
    return match s {
        Status.Ok => 1,
        Status.Err => 2,
    };
}

export "C" fn test_frozen_enum_field() -> i64 {
    let r1: FrozenReport = FrozenReport.{ code: 200, status: Status.Ok };
    let r2: FrozenReport = FrozenReport.{ code: 500, status: Status.Err };
    return r1.code + status_to_code(r1.status) + r2.code + status_to_code(r2.status);
}

export "C" fn resilient_set_err(inout r: ResilientReport) -> unit {
    r.status = Status.Err;
    r.code = 404;
    return;
}

export "C" fn resilient_eval(inout r: ResilientReport) -> i64 {
    return r.code + status_to_code(r.status);
}
"#,
    )
    .expect("write status_lib.fmx");

    let c_out = dir.join("status_lib.c");
    let emit = fermix_cmd()
        .args(["build", "--lib", "--emit-c", fmx_path.to_str().unwrap()])
        .output()
        .expect("run fermix build --lib --emit-c");
    assert!(
        emit.status.success(),
        "emit-c failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );

    let c_src = String::from_utf8_lossy(&emit.stdout).into_owned();
    let enum_pos = c_src
        .find("typedef struct fermix_enum_Status")
        .expect("enum typedef present");
    let frozen_pos = c_src
        .find("typedef struct fermix_frozen_FrozenReport")
        .expect("frozen struct typedef present");
    assert!(
        enum_pos < frozen_pos,
        "enum typedef must be emitted before frozen struct typedef referencing it"
    );

    std::fs::write(&c_out, &c_src).expect("write generated C");
    let vwt_sym = c_src
        .lines()
        .find_map(|line| {
            let marker = "FERMIX_EXPORT const FermixValueWitnessTable *";
            let rest = line.strip_prefix(marker)?;
            let name = rest.split('(').next()?;
            Some(name.to_string())
        })
        .expect("find exported VWT symbol");

    let host_c = dir.join("host.c");
    std::fs::write(
        &host_c,
        format!(
            r#"#include <assert.h>
#include <stddef.h>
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
extern int64_t test_frozen_enum_field(void);
extern void resilient_set_err(void *r);
extern int64_t resilient_eval(void *r);

int main(void) {{
    assert(test_frozen_enum_field() == 703);

    const FermixValueWitnessTable *vwt = {vwt_sym}();
    void *r = aligned_alloc(vwt->align, vwt->stride);
    assert(r != NULL);
    vwt->init_default(r);
    assert(resilient_eval(r) == 1);
    resilient_set_err(r);
    assert(resilient_eval(r) == 406);
    vwt->destroy(r);
    free(r);
    return 0;
}}
"#
        ),
    )
    .expect("write host.c");

    let host_exe = dir.join("host_enum");
    let cc = std::process::Command::new("gcc")
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            c_out.to_str().unwrap(),
            host_c.to_str().unwrap(),
            "-o",
            host_exe.to_str().unwrap(),
        ])
        .output()
        .expect("compile host_enum");
    assert!(
        cc.status.success(),
        "gcc failed:\n{}",
        String::from_utf8_lossy(&cc.stderr)
    );

    let run = std::process::Command::new(&host_exe)
        .output()
        .expect("run host_enum");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "host_enum failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn if_else_value_expression_e2e() {
    let dir = std::env::temp_dir().join("fermix_cli_e2e_if_value_expr");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let fmx_path = dir.join("if_expr.fmx");
    std::fs::write(
        &fmx_path,
        r#"
module if_expr;

fn sign_mask(n: i64) -> u64 {
    let mask: u64 = if n < 0 { 0xFFFFFFFFFFFFFFFF as u64 } else { 0 as u64 };
    return mask;
}

fn abs_i64(n: i64) -> i64 {
    let v: i64 = if n < 0 { -n } else { n };
    return v;
}

fn classify(n: i64) -> i64 {
    let bucket: i64 = if n < 0 {
        let base: i64 = -10;
        base - 1
    } else if n == 0 {
        0
    } else if n < 100 {
        1
    } else {
        2
    };
    return bucket;
}

fn main() {
    let m_neg: u64 = sign_mask(-5);
    let m_pos: u64 = sign_mask(5);
    let a1: i64 = abs_i64(-42);
    let a2: i64 = abs_i64(17);
    let c0: i64 = classify(-3);
    let c1: i64 = classify(0);
    let c2: i64 = classify(50);
    let c3: i64 = classify(500);
    @print("m_neg", m_neg);
    @print("m_pos", m_pos);
    @print("a1", a1);
    @print("a2", a2);
    @print("c0", c0);
    @print("c1", c1);
    @print("c2", c2);
    @print("c3", c3);
}
"#,
    )
    .expect("write if_expr.fmx");

    let run = fermix_cmd()
        .args(["run", fmx_path.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "fermix run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "m_neg=18446744073709551615\nm_pos=0\na1=42\na2=17\nc0=-11\nc1=0\nc2=1\nc3=2\n"
    );
}

#[test]
fn s2_multi_capability_raw_block_cli_check_e2e() {
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("fermix_s2_raw_multi_{pid}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let ok_path = dir.join("raw_multi_ok.fmx");
    std::fs::write(
        &ok_path,
        r#"
fn kernel_ok() -> i64 using(Mem, Asm) {
    raw(Mem, Asm) {
        let a: i64 = 1;
    }
    return raw(Mem, Asm) { 42 };
}

fn main() -> i32 {
    return 0;
}
"#,
    )
    .expect("write raw_multi_ok.fmx");

    let ok_out = fermix_cmd()
        .args(["check", ok_path.to_str().unwrap()])
        .output()
        .expect("run fermix check ok");
    assert!(
        ok_out.status.success(),
        "expected raw(Mem, Asm) with using(Mem, Asm) to pass check:
stdout: {}
stderr: {}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );

    let bad_path = dir.join("raw_multi_missing_asm.fmx");
    std::fs::write(
        &bad_path,
        r#"
fn kernel_bad() -> i64 using(Mem) {
    return raw(Mem, Asm) { 42 };
}

fn main() -> i32 {
    return 0;
}
"#,
    )
    .expect("write raw_multi_missing_asm.fmx");

    let bad_out = fermix_cmd()
        .args(["check", bad_path.to_str().unwrap()])
        .output()
        .expect("run fermix check bad");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !bad_out.status.success(),
        "expected raw(Mem, Asm) without using(Asm) to fail check"
    );
    let combined = format!(
        "{}
{}",
        String::from_utf8_lossy(&bad_out.stdout),
        String::from_utf8_lossy(&bad_out.stderr)
    );
    assert!(
        combined.contains("E2007") && combined.contains("Asm"),
        "expected E2007 mentioning Asm, got:
{combined}"
    );
}

fn fresh_tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fermix_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create tmp dir");
    dir
}

#[test]
fn p05_e3_struct_lit_ll2_and_anonymous_inference_e2e() {
    let dir = fresh_tmp_dir("p05_e3_struct_lit");
    let src = dir.join("e3_struct_lit.fmx");
    std::fs::write(
        &src,
        r#"
frozen struct Point {
    x: i64,
    y: i64,
}

frozen struct Segment {
    start: Point,
    end: Point,
}

fn make_point(a: i64, b: i64) -> Point {
    return .{ x: a, y: b };
}

fn sum_point(p: Point) -> i64 {
    return p.x + p.y;
}

fn main() -> i32 {
    let p: Point = .{ x: 10, y: 20 };
    let seg: Segment = .{
        start: .{ x: 1, y: 2 },
        end: make_point(3, 4),
    };
    let arg_sum: i64 = sum_point(.{ x: 5, y: 6 });
    var cond_ok: i64 = 0;
    if Point.{ x: 7, y: 8 }.x == 7 {
        cond_ok = 1;
    }
    let total: i64 = p.x + p.y + seg.start.x + seg.start.y + seg.end.x + seg.end.y + arg_sum + cond_ok;
    @print("total", total);
    return 0;
}
"#,
    )
    .expect("write e3_struct_lit.fmx");

    let chk = fermix_cmd()
        .args(["check", src.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let run = fermix_cmd()
        .args(["run", src.to_str().unwrap()])
        .output()
        .expect("run fermix run");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    // 10 + 20 + 1 + 2 + 3 + 4 + (5 + 6) + 1 = 52
    assert!(
        stdout.contains("total=52"),
        "expected total=52, got:\n{stdout}"
    );
}

#[test]
fn p05_e1_e1bis_mem_intrinsics_gcc_asan_ubsan_e2e() {
    let dir = fresh_tmp_dir("p05_e1_mem_intrinsics");
    let src = dir.join("mem_intrinsics.fmx");
    let c_out = dir.join("mem_intrinsics.c");
    let bin_out = dir.join(if cfg!(windows) {
        "mem_intrinsics.exe"
    } else {
        "mem_intrinsics"
    });
    std::fs::write(
        &src,
        r#"
fn exercise_mem() -> i64 using(Mem) {
    var reg: u32 = 100;
    let ro_val: u32 = raw(Mem) {
        let ro_ptr: *u32 = @ptr_of(reg);
        @volatile_read.[u32](ro_ptr)
    };
    let roundtrip_val: u32 = raw(Mem) {
        let mut_ptr: *var u32 = @ptr_mut(inout reg);
        let addr: usize = @ptr_to_int(mut_ptr);
        let rebuilt: *var u32 = @int_to_ptr.[*var u32](addr);
        @volatile_write.[u32](rebuilt, 777);
        let rebuilt_ro: *u32 = @int_to_ptr.[u32](addr);
        @volatile_read.[u32](rebuilt_ro)
    };
    return (ro_val as i64) + (roundtrip_val as i64) + (reg as i64);
}

fn main() -> i32 using(Mem) {
    let res: i64 = exercise_mem();
    @print("mem_res", res);
    return 0;
}
"#,
    )
    .expect("write mem_intrinsics.fmx");

    // 1. Static check must pass
    let chk = fermix_cmd()
        .args(["check", src.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    // 2. Emit C23 and verify volatile read/write codegen
    let emit = fermix_cmd()
        .args(["build", "--emit-c", src.to_str().unwrap()])
        .output()
        .expect("run fermix build --emit-c");
    assert!(
        emit.status.success(),
        "emit-c failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );
    let c_code = String::from_utf8_lossy(&emit.stdout).to_string();
    std::fs::write(&c_out, &c_code).expect("write generated C");
    assert!(
        c_code.contains("(*(volatile uint32_t*)("),
        "expected volatile uint32_t read/write in C23 output, got:\n{c_code}"
    );

    // 3. Compile with C23 compiler (-std=c23 -O2 -Wall -Wextra -Werror + ASan/UBSan on non-Windows) and run
    let cc = std::env::var("CC").unwrap_or_else(|_| "gcc".to_string());
    let mut cc_cmd = std::process::Command::new(&cc);
    cc_cmd.args(["-std=c23", "-O2", "-fwrapv", "-Wall", "-Wextra", "-Werror"]);
    if !cfg!(windows) {
        cc_cmd.args(["-fsanitize=address,undefined"]);
    }
    cc_cmd.arg(&c_out).arg("-o").arg(&bin_out);
    let cc_res = cc_cmd.output().expect("invoke C compiler");
    assert!(
        cc_res.status.success(),
        "C23 compile failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&cc_res.stdout),
        String::from_utf8_lossy(&cc_res.stderr)
    );

    let run = std::process::Command::new(&bin_out)
        .output()
        .expect("run compiled binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    // 100 + 777 + 777 = 1654
    assert!(
        stdout.contains("mem_res=1654"),
        "expected mem_res=1654, got:\n{stdout}"
    );
}

#[test]
fn p05_e1_e1bis_negative_checker_gates() {
    let dir = fresh_tmp_dir("p05_e1_negatives");

    // 1. `as` int <-> ptr casts rejected with E1006
    let cast_file = dir.join("bad_int_ptr_cast.fmx");
    std::fs::write(
        &cast_file,
        r#"
fn bad_casts(p: *u32, addr: usize) -> i64 using(Mem) {
    let p2: *u32 = addr as *u32;
    let a2: usize = p as usize;
    return (a2 as i64);
}
fn main() -> i32 { return 0; }
"#,
    )
    .expect("write bad_int_ptr_cast.fmx");
    let out = fermix_cmd()
        .args(["check", cast_file.to_str().unwrap()])
        .output()
        .expect("check bad_int_ptr_cast");
    assert!(!out.status.success(), "int<->ptr as casts must fail");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("E1006") && text.contains("@int_to_ptr") && text.contains("@ptr_to_int"),
        "expected E1006 with @int_to_ptr/@ptr_to_int hints, got:\n{text}"
    );

    // 2. All 6 intrinsics called outside raw(Mem) must fail with E2007
    let cases = [
        ("ptr_of", "let x: u32 = 1; let p: *u32 = @ptr_of(x);"),
        (
            "ptr_mut",
            "var x: u32 = 1; let p: *var u32 = @ptr_mut(inout x);",
        ),
        (
            "int_to_ptr",
            "let a: usize = 0; let p: *u32 = @int_to_ptr.[*u32](a);",
        ),
        ("ptr_to_int", "let a: usize = @ptr_to_int(p);"),
        ("volatile_read", "let v: u32 = @volatile_read.[u32](p);"),
        ("volatile_write", "@volatile_write.[u32](mp, 1);"),
    ];
    for (name, stmt) in cases {
        let f = dir.join(format!("no_raw_{name}.fmx"));
        std::fs::write(
            &f,
            format!(
                r#"
fn bad_{name}(p: *u32, mp: *var u32) -> i64 using(Mem) {{
    {stmt}
    return 0;
}}
fn main() -> i32 {{ return 0; }}
"#
            ),
        )
        .expect("write no_raw case");
        let out = fermix_cmd()
            .args(["check", f.to_str().unwrap()])
            .output()
            .expect("check no_raw case");
        assert!(
            !out.status.success(),
            "calling @{name} outside raw(Mem) must fail"
        );
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("E2007"),
            "expected E2007 for @{name} outside raw(Mem), got:\n{text}"
        );
    }

    // 3. @ptr_mut mutability (E1008) & exclusivity (E1003) + @volatile_write on *T (E1006)
    let mut_file = dir.join("bad_ptr_mut_and_ro_write.fmx");
    std::fs::write(
        &mut_file,
        r#"
fn take_two(a: *var u32, b: *var u32) -> i64 { return 0; }

fn bad_mut_checks() -> i64 using(Mem) {
    let immut: u32 = 1;
    var x: u32 = 2;
    return raw(Mem) {
        let p_bad: *var u32 = @ptr_mut(inout immut);
        let ro: *u32 = @ptr_of(immut);
        @volatile_write.[u32](ro, 9);
        take_two(@ptr_mut(inout x), @ptr_mut(inout x))
    };
}
fn main() -> i32 { return 0; }
"#,
    )
    .expect("write bad_ptr_mut_and_ro_write.fmx");
    let out = fermix_cmd()
        .args(["check", mut_file.to_str().unwrap()])
        .output()
        .expect("check bad_ptr_mut_and_ro_write");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!out.status.success(), "bad ptr_mut/ro_write must fail");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("E1008") && text.contains("E1003") && text.contains("E1006"),
        "expected E1008, E1003, and E1006, got:\n{text}"
    );
}

#[test]
fn narrow_int_compact_layout_and_c23_abi() {
    let dir = std::env::temp_dir().join(format!("fermix_narrow_layout_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let src_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bootstrap/stage1/tests/test_narrow_int_layout.fmx");
    let bin_path = dir.join("test_narrow_int_layout");

    // 1. Stage-0 check + build + run
    let chk = fermix_cmd()
        .args(["check", src_path.to_str().unwrap()])
        .output()
        .expect("run fermix check");
    assert!(
        chk.status.success(),
        "Stage-0 check failed:\n{}\n{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    let bld = fermix_cmd()
        .args([
            "build",
            src_path.to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("run fermix build");
    assert!(
        bld.status.success(),
        "Stage-0 build failed:\n{}\n{}",
        String::from_utf8_lossy(&bld.stdout),
        String::from_utf8_lossy(&bld.stderr)
    );
    let run = Command::new(&bin_path)
        .output()
        .expect("run compiled narrow_int binary");
    assert!(
        run.status.success(),
        "compiled narrow_int binary exited with {:?}",
        run.status.code()
    );

    // 2. Stage-0 export-h emits exact C23 fixed-width types and compact arrays
    let hdr_path = dir.join("narrow_layout.h");
    let exp = fermix_cmd()
        .args([
            "export-h",
            src_path.to_str().unwrap(),
            "-o",
            hdr_path.to_str().unwrap(),
        ])
        .output()
        .expect("run fermix export-h");
    assert!(
        exp.status.success(),
        "Stage-0 export-h failed:\n{}\n{}",
        String::from_utf8_lossy(&exp.stdout),
        String::from_utf8_lossy(&exp.stderr)
    );
    let hdr = std::fs::read_to_string(&hdr_path).expect("read exported header");
    for expected in [
        "uint8_t magic;",
        "uint8_t flags;",
        "uint8_t payload[4];",
        "uint16_t crc;",
        "int8_t status;",
        "int16_t temp_c;",
        "uint32_t ticks;",
        "int32_t bias;",
        "int16_t samples[4];",
        "uint16_t adc[4];",
    ] {
        assert!(
            hdr.contains(expected),
            "expected `{expected}` in exported C23 header, got:\n{hdr}"
        );
    }

    // 3. Verify sizeof/alignof in C23 host with -Wall -Wextra -Werror
    let host_c = dir.join("check_layout.c");
    std::fs::write(
        &host_c,
        r#"#include <stdalign.h>
#include "narrow_layout.h"

_Static_assert(sizeof(UartFrame) == 8, "UartFrame must be 8 bytes");
_Static_assert(alignof(UartFrame) == 2, "UartFrame align must be 2 bytes");
_Static_assert(sizeof(SensorSample) == 28, "SensorSample must be 28 bytes");
_Static_assert(alignof(SensorSample) == 4, "SensorSample align must be 4 bytes");

int main(void) { return 0; }
"#,
    )
    .expect("write check_layout.c");
    let host_bin = dir.join("check_layout");
    let cc = std::env::var("CC").unwrap_or_else(|_| "gcc".to_string());
    let cc_out = Command::new(&cc)
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            dir.to_str().unwrap(),
            host_c.to_str().unwrap(),
            "-o",
            host_bin.to_str().unwrap(),
        ])
        .output()
        .expect("compile C23 layout host");
    assert!(
        cc_out.status.success(),
        "C23 layout static_assert failed:\n{}",
        String::from_utf8_lossy(&cc_out.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn narrow_int_implicit_narrowing_e1006_parity() {
    let dir =
        std::env::temp_dir().join(format!("fermix_narrow_e1006_parity_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let neg_cases = [
        (
            "init_i64_to_u8",
            "fn bad(w: i64) -> u8 { let b: u8 = w; return b; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "assign_u32_to_u16",
            "fn bad(w: u32) -> u16 { var v: u16 = 0; v = w; return v; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "return_i32_to_i8",
            "fn bad(w: i32) -> i8 { return w; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "call_i64_to_u16",
            "fn take_u16(x: u16) -> u16 { return x; }\nfn bad(w: i64) -> u16 { return take_u16(w); }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "signed_unsigned_i8_to_u8",
            "fn bad(s: i8) -> u8 { let u: u8 = s; return u; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "signed_unsigned_u16_to_i16",
            "fn bad(u: u16) -> i16 { var s: i16 = 0; s = u; return s; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "lit_u8_256",
            "fn bad() -> u8 { let b: u8 = 256; return b; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "lit_u8_neg1",
            "fn bad() -> u8 { let b: u8 = -1; return b; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "lit_i8_128",
            "fn bad() -> i8 { let s: i8 = 128; return s; }\nfn main() -> i32 { return 0; }\n",
        ),
        (
            "lit_i8_neg129",
            "fn bad() -> i8 { let s: i8 = -129; return s; }\nfn main() -> i32 { return 0; }\n",
        ),
    ];

    for (name, code) in neg_cases {
        let f = dir.join(format!("neg_{name}.fmx"));
        std::fs::write(&f, code).expect("write negative narrow case");
        let out = fermix_cmd()
            .args(["check", f.to_str().unwrap()])
            .output()
            .expect("check negative narrow case");
        assert!(
            !out.status.success(),
            "narrow-int case `{name}` must fail with E1006"
        );
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("E1006"),
            "expected E1006 for `{name}`, got:\n{text}"
        );
    }

    // Positive: in-range literals & explicit `as` casts pass
    let pos_f = dir.join("pos_narrow_casts.fmx");
    std::fs::write(
        &pos_f,
        r#"fn take_u8(x: u8) -> u8 { return x; }
fn ok(w: i64, u: u32, s: i32) -> i8 {
    let b: u8 = 0xAA;
    let t: i16 = -40;
    let lo: i8 = -128;
    var v: u16 = u as u16;
    v = (w as u16) + (b as u16);
    let _c: u8 = take_u8(w as u8);
    let _k: i16 = t + (v as i16);
    return (s as i8) + lo;
}
fn main() -> i32 { return 0; }
"#,
    )
    .expect("write positive narrow case");
    let pos_out = fermix_cmd()
        .args(["check", pos_f.to_str().unwrap()])
        .output()
        .expect("check positive narrow case");
    assert!(
        pos_out.status.success(),
        "explicit narrow casts & in-range literals must pass:\n{}\n{}",
        String::from_utf8_lossy(&pos_out.stdout),
        String::from_utf8_lossy(&pos_out.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stage0_exhaustive_match_e3005_parity() {
    let dir = std::env::temp_dir().join("fermix_stage0_e3005_parity");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let neg_cases: [(&str, &str); 6] = [
        (
            "unit_enum_missing_variant",
            r#"enum MotorState { Idle, Armed, Running, Fault }
fn bad(s: MotorState) -> i64 {
    return match s {
        MotorState.Idle => 1,
        MotorState.Armed => 2,
        MotorState.Running => 3,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "payload_enum_missing_variant",
            r#"enum Event { Ping, Data(i64), Close(u8) }
fn bad(e: Event) -> i64 {
    return match e {
        Event.Ping => 1,
        Event.Data(v) => v,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "bool_missing_false",
            r#"fn bad(b: bool) -> i64 {
    return match b {
        true => 1,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "bool_missing_true",
            r#"fn bad(b: bool) -> i64 {
    return match b {
        false => 0,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "i64_missing_wildcard",
            r#"fn bad(x: i64) -> i64 {
    return match x {
        0 => 10,
        1 => 20,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "u8_missing_wildcard",
            r#"fn bad(x: u8) -> i64 {
    return match x {
        0 => 10,
        1 => 20,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
    ];

    for (name, code) in neg_cases {
        let f = dir.join(format!("neg_{name}.fmx"));
        std::fs::write(&f, code).expect("write negative e3005 case");
        let out = fermix_cmd()
            .args(["check", f.to_str().unwrap()])
            .output()
            .expect("check negative e3005 case");
        assert!(
            !out.status.success(),
            "exhaustive match case `{name}` must fail with E3005"
        );
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("E3005"),
            "expected E3005 for `{name}`, got:\n{text}"
        );
    }

    let pos_cases: [(&str, &str); 2] = [
        (
            "exhaustive_unit_enum_no_wildcard",
            r#"enum MotorState { Idle, Armed, Running, Fault }
fn ok(s: MotorState) -> i64 {
    return match s {
        MotorState.Idle => 1,
        MotorState.Armed => 2,
        MotorState.Running => 3,
        MotorState.Fault => 4,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "exhaustive_bool_no_wildcard",
            r#"fn ok(b: bool) -> i64 {
    return match b {
        true => 1,
        false => 0,
    };
}
fn main() -> i32 { return 0; }
"#,
        ),
    ];

    for (name, code) in pos_cases {
        let f = dir.join(format!("pos_{name}.fmx"));
        std::fs::write(&f, code).expect("write positive exhaustive case");
        let out = fermix_cmd()
            .args(["check", f.to_str().unwrap()])
            .output()
            .expect("check positive exhaustive case");
        assert!(
            out.status.success(),
            "exhaustive match case `{name}` must pass:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stage0_unit_enum_bool_int_match_c23_e2e() {
    let dir = std::env::temp_dir().join("fermix_stage0_enum_bool_int_e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let src = dir.join("unit_enum_match.fmx");
    std::fs::write(
        &src,
        r#"enum MotorState { Idle, Armed, Running, Fault }

fn state_code(s: MotorState) -> i64 {
    return match s {
        MotorState.Idle => 10,
        MotorState.Armed => 20,
        MotorState.Running => 30,
        MotorState.Fault => 99,
    };
}

fn bool_weight(flag: bool) -> i64 {
    return match flag {
        true => 7,
        false => 3,
    };
}

fn classify_u8(cmd: u8) -> i64 {
    return match cmd {
        0 => 100,
        1 => 200,
        _ => 999,
    };
}

fn classify_i64(code: i64) -> i64 {
    return match code {
        0 => 0,
        1 => 10,
        2 => 20,
        _ => -1,
    };
}

fn main() -> i32 {
    if state_code(MotorState.Idle) != 10 { return 1; }
    if state_code(MotorState.Fault) != 99 { return 2; }
    if bool_weight(true) != 7 { return 3; }
    if bool_weight(false) != 3 { return 4; }
    let u0: u8 = 0;
    let u9: u8 = 9;
    if classify_u8(u0) != 100 { return 5; }
    if classify_u8(u9) != 999 { return 6; }
    if classify_i64(2) != 20 { return 7; }
    if classify_i64(42) != -1 { return 8; }
    return 0;
}
"#,
    )
    .expect("write e2e match test");

    let emit = fermix_cmd()
        .args(["build", "--emit-c", src.to_str().unwrap()])
        .output()
        .expect("emit-c unit enum match");
    assert!(
        emit.status.success(),
        "emit-c failed:\n{}\n{}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );
    let c_code = String::from_utf8_lossy(&emit.stdout);
    assert!(
        c_code.contains("switch ("),
        "expected C23 switch in emitted C, got:\n{c_code}"
    );

    let bin = dir.join("unit_enum_match_bin");
    let build = fermix_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .expect("build unit enum match");
    assert!(
        build.status.success(),
        "build failed:\n{}\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().expect("run unit enum match");
    assert!(
        run.status.success(),
        "binary failed with code {:?}:\n{}\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn abi_module_ssot_dual_c_rust_parity_and_slice_gate() {
    let dir = std::env::temp_dir().join("fermix_stage0_abi_ssot_parity_gate");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    // 1. Narrow int layout: Stage-0 export-h + bindgen-rust + dual C/Rust parity
    let narrow_src = "bootstrap/stage1/tests/test_narrow_int_layout.fmx";
    let narrow_h = dir.join("narrow.h");
    let narrow_rs = dir.join("narrow_bindings.rs");
    let exp_n = fermix_cmd()
        .args(["export-h", narrow_src, "-o", narrow_h.to_str().unwrap()])
        .output()
        .expect("stage0 export-h narrow");
    assert!(
        exp_n.status.success(),
        "export-h narrow failed:\n{}\n{}",
        String::from_utf8_lossy(&exp_n.stdout),
        String::from_utf8_lossy(&exp_n.stderr)
    );
    let bg_n = fermix_cmd()
        .args([
            "bindgen-rust",
            narrow_src,
            "-o",
            narrow_rs.to_str().unwrap(),
        ])
        .output()
        .expect("stage0 bindgen-rust narrow");
    assert!(
        bg_n.status.success(),
        "bindgen-rust narrow failed:\n{}\n{}",
        String::from_utf8_lossy(&bg_n.stdout),
        String::from_utf8_lossy(&bg_n.stderr)
    );

    // 2. Unit enum match: Stage-0 export-h + bindgen-rust + dual C/Rust parity
    let enum_src = "bootstrap/stage1/tests/test_unit_enum_match.fmx";
    let enum_h = dir.join("unit_enum.h");
    let enum_rs = dir.join("enum_bindings.rs");
    let exp_e = fermix_cmd()
        .args(["export-h", enum_src, "-o", enum_h.to_str().unwrap()])
        .output()
        .expect("stage0 export-h enum");
    assert!(
        exp_e.status.success(),
        "export-h enum failed:\n{}\n{}",
        String::from_utf8_lossy(&exp_e.stdout),
        String::from_utf8_lossy(&exp_e.stderr)
    );
    let bg_e = fermix_cmd()
        .args(["bindgen-rust", enum_src, "-o", enum_rs.to_str().unwrap()])
        .output()
        .expect("stage0 bindgen-rust enum");
    assert!(
        bg_e.status.success(),
        "bindgen-rust enum failed:\n{}\n{}",
        String::from_utf8_lossy(&bg_e.stdout),
        String::from_utf8_lossy(&bg_e.stderr)
    );

    // 3. Slice [u8] / inout [u8] ABI projection: Stage-0 export-h + bindgen-rust + rustc
    let slice_src = dir.join("slice_abi_fixture.fmx");
    std::fs::write(
        &slice_src,
        r#"export "C" fn sum_bytes(data: [u8]) -> u64 {
    return 0;
}

export "C" fn fill_bytes(inout buf: [u8], val: u8) -> i64 {
    return 0;
}
"#,
    )
    .expect("write slice fixture");
    let slice_h = dir.join("slice_abi.h");
    let slice_rs = dir.join("slice_abi.rs");
    let exp_s = fermix_cmd()
        .args([
            "export-h",
            slice_src.to_str().unwrap(),
            "-o",
            slice_h.to_str().unwrap(),
        ])
        .output()
        .expect("stage0 export-h slice");
    assert!(
        exp_s.status.success(),
        "export-h slice failed:\n{}\n{}",
        String::from_utf8_lossy(&exp_s.stdout),
        String::from_utf8_lossy(&exp_s.stderr)
    );
    let bg_s = fermix_cmd()
        .args([
            "bindgen-rust",
            slice_src.to_str().unwrap(),
            "-o",
            slice_rs.to_str().unwrap(),
        ])
        .output()
        .expect("stage0 bindgen-rust slice");
    assert!(
        bg_s.status.success(),
        "bindgen-rust slice failed:\n{}\n{}",
        String::from_utf8_lossy(&bg_s.stdout),
        String::from_utf8_lossy(&bg_s.stderr)
    );
    let slice_h_text = std::fs::read_to_string(&slice_h).expect("read slice.h");
    let slice_rs_text = std::fs::read_to_string(&slice_rs).expect("read slice.rs");
    assert!(
        slice_h_text.contains("const uint8_t * FMX_RESTRICT data_ptr, size_t data_len"),
        "expected read-only slice in C header, got:\n{slice_h_text}"
    );
    assert!(
        slice_h_text.contains("uint8_t * FMX_RESTRICT buf_ptr, size_t buf_len"),
        "expected mutable slice in C header, got:\n{slice_h_text}"
    );
    assert!(
        slice_rs_text.contains("data: &[u8]")
            && slice_rs_text.contains("data.as_ptr(), data.len()"),
        "expected safe &[u8] wrapper in Rust bindings, got:\n{slice_rs_text}"
    );
    assert!(
        slice_rs_text.contains("buf: &mut [u8]")
            && slice_rs_text.contains("buf.as_mut_ptr(), buf.len()"),
        "expected safe &mut [u8] wrapper in Rust bindings, got:\n{slice_rs_text}"
    );

    let rustc_slice = Command::new("rustc")
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            slice_rs.to_str().unwrap(),
            "-o",
            dir.join("libslice_abi.rlib").to_str().unwrap(),
        ])
        .output()
        .expect("rustc slice bindings");
    assert!(
        rustc_slice.status.success(),
        "rustc failed on slice bindings:\n{}",
        String::from_utf8_lossy(&rustc_slice.stderr)
    );

    #[cfg(windows)]
    {
        for (rs_path, out_name) in [
            (&narrow_rs, "libnarrow_bindings.rlib"),
            (&enum_rs, "libenum_bindings.rlib"),
        ] {
            let out = Command::new("rustc")
                .args([
                    "--edition",
                    "2024",
                    "--crate-type",
                    "lib",
                    rs_path.to_str().unwrap(),
                    "-o",
                    dir.join(out_name).to_str().unwrap(),
                ])
                .output()
                .expect("rustc compile bindings on windows");
            assert!(
                out.status.success(),
                "rustc failed on {}:\n{}",
                rs_path.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[cfg(not(windows))]
    {
        let cc = std::env::var("CC").unwrap_or_else(|_| "gcc".to_string());

        // Emit C23 objects for narrow + enum via Stage-0 and link directly with rustc drivers
        let emit_n = fermix_cmd()
            .args(["build", "--emit-c", narrow_src])
            .output()
            .expect("stage0 emit-c narrow");
        assert!(
            emit_n.status.success(),
            "stage0 emit-c narrow failed:\n{}",
            String::from_utf8_lossy(&emit_n.stderr)
        );
        let narrow_c = dir.join("narrow_s0.c");
        let narrow_o = dir.join("narrow_s0.o");
        std::fs::write(&narrow_c, &emit_n.stdout).expect("write narrow_s0.c");
        let cc_n = Command::new(&cc)
            .args([
                "-std=c23",
                "-O2",
                "-Dmain=fermix_test_main",
                "-c",
                narrow_c.to_str().unwrap(),
                "-o",
                narrow_o.to_str().unwrap(),
            ])
            .output()
            .expect("compile narrow_s0.c");
        assert!(
            cc_n.status.success(),
            "cc narrow_s0.c failed:\n{}",
            String::from_utf8_lossy(&cc_n.stderr)
        );

        let narrow_driver = dir.join("narrow_driver.rs");
        std::fs::write(
            &narrow_driver,
            r#"mod narrow_bindings;
use narrow_bindings::*;

#[forbid(unsafe_code)]
fn main() {
    assert_eq!(std::mem::size_of::<UartFrame>(), 8);
    assert_eq!(std::mem::align_of::<UartFrame>(), 2);
    assert_eq!(std::mem::size_of::<SensorSample>(), 28);
    assert_eq!(std::mem::align_of::<SensorSample>(), 4);
    let f = UartFrame { magic: 0xAA, flags: 0x05, payload: [1, 2, 3, 4], crc: 0 };
    assert_eq!(uart_checksum(f), 185);
    assert_eq!(narrow_roundtrip(-128, -40, -50000, 0xAA, 65535, 100000), 115537);
}
"#,
        )
        .expect("write narrow_driver.rs");
        let narrow_bin = dir.join("narrow_driver");
        let rc_n = Command::new("rustc")
            .args([
                "--edition",
                "2024",
                narrow_driver.to_str().unwrap(),
                "-C",
                &format!("link-arg={}", narrow_o.display()),
                "-o",
                narrow_bin.to_str().unwrap(),
            ])
            .output()
            .expect("rustc narrow_driver");
        assert!(
            rc_n.status.success(),
            "rustc narrow_driver failed:\n{}",
            String::from_utf8_lossy(&rc_n.stderr)
        );
        let run_n = Command::new(&narrow_bin)
            .output()
            .expect("run narrow_driver");
        assert!(
            run_n.status.success(),
            "narrow_driver failed:\n{}\n{}",
            String::from_utf8_lossy(&run_n.stdout),
            String::from_utf8_lossy(&run_n.stderr)
        );

        let enum_c = dir.join("enum_s0_impl.c");
        let enum_o = dir.join("enum_s0.o");
        std::fs::write(
            &enum_c,
            r#"#include "unit_enum.h"
#include <stddef.h>
_Static_assert(sizeof(MotorState) == 4, "C23 MotorState size must be 4");
_Static_assert(alignof(MotorState) == 4, "C23 MotorState align must be 4");
_Static_assert(sizeof(MotorController) == 8, "C23 MotorController size must be 8");
_Static_assert(alignof(MotorController) == 4, "C23 MotorController align must be 4");
_Static_assert(offsetof(MotorController, rpm) == 4, "C23 MotorController.rpm offset must be 4");

int64_t motor_state_code(MotorState s) {
    switch (s) {
        case MotorState_Idle: return 10;
        case MotorState_Armed: return 20;
        case MotorState_Running: return 30;
        case MotorState_Fault: return 99;
    }
    return -1;
}
int64_t controller_power(MotorController ctrl) {
    switch (ctrl.state) {
        case MotorState_Idle: return 0;
        case MotorState_Armed: return 1;
        case MotorState_Running: return (int64_t)ctrl.rpm;
        case MotorState_Fault: return -1;
    }
    return -1;
}
int64_t bool_to_weight(bool flag) { return flag ? 7 : 3; }
int64_t classify_u8(uint8_t cmd) { return cmd == 0 ? 100 : (cmd == 1 ? 200 : 999); }
int64_t classify_i64(int64_t code) { return (code >= 0 && code <= 2) ? code * 10 : -1; }
"#,
        )
        .expect("write enum_s0_impl.c");
        let cc_e = Command::new(&cc)
            .args([
                "-std=c23",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-I",
                dir.to_str().unwrap(),
                "-c",
                enum_c.to_str().unwrap(),
                "-o",
                enum_o.to_str().unwrap(),
            ])
            .output()
            .expect("compile enum_s0_impl.c");
        assert!(
            cc_e.status.success(),
            "cc enum_s0.c failed:\n{}",
            String::from_utf8_lossy(&cc_e.stderr)
        );

        let enum_driver = dir.join("enum_driver.rs");
        std::fs::write(
            &enum_driver,
            r#"mod enum_bindings;
use enum_bindings::*;

#[forbid(unsafe_code)]
fn main() {
    assert_eq!(std::mem::size_of::<MotorState>(), 4);
    assert_eq!(std::mem::align_of::<MotorState>(), 4);
    assert_eq!(std::mem::size_of::<MotorController>(), 8);
    assert_eq!(std::mem::align_of::<MotorController>(), 4);
    assert_eq!(motor_state_code(MotorState::Idle), 10);
    assert_eq!(motor_state_code(MotorState::Armed), 20);
    assert_eq!(motor_state_code(MotorState::Running), 30);
    assert_eq!(motor_state_code(MotorState::Fault), 99);
    let ctrl = MotorController { state: MotorState::Running, rpm: 1800, flags: 1 };
    assert_eq!(controller_power(ctrl), 1800);
    assert_eq!(bool_to_weight(true), 7);
    assert_eq!(bool_to_weight(false), 3);
    assert_eq!(classify_u8(0), 100);
    assert_eq!(classify_u8(7), 999);
    assert_eq!(classify_i64(2), 20);
    assert_eq!(classify_i64(-5), -1);
}
"#,
        )
        .expect("write enum_driver.rs");
        let enum_bin = dir.join("enum_driver");
        let rc_e = Command::new("rustc")
            .args([
                "--edition",
                "2024",
                enum_driver.to_str().unwrap(),
                "-C",
                &format!("link-arg={}", enum_o.display()),
                "-o",
                enum_bin.to_str().unwrap(),
            ])
            .output()
            .expect("rustc enum_driver");
        assert!(
            rc_e.status.success(),
            "rustc enum_driver failed:\n{}",
            String::from_utf8_lossy(&rc_e.stderr)
        );
        let run_e = Command::new(&enum_bin).output().expect("run enum_driver");
        assert!(
            run_e.status.success(),
            "enum_driver failed:\n{}\n{}",
            String::from_utf8_lossy(&run_e.stdout),
            String::from_utf8_lossy(&run_e.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
