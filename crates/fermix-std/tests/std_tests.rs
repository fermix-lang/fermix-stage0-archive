use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fermix_abi::TargetAbi;
use fermix_std::{
    C23_STRICT_FLAGS, FERMIX_STD_COLLECTIONS, FERMIX_STD_HEADER, FERMIX_STD_PRELUDE,
    FERMIX_STD_SOURCE, FERMIX_STD_SYNC, build_static_runtime, configure_compiler_env,
    fermix_buffer_abi_layout, fermix_handle_abi_layout, find_c23_compiler,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("fermix_std_test_{tag}_{pid}_{id}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn embedded_assets_and_prelude_cover_all_runtime_symbols() {
    assert!(FERMIX_STD_HEADER.contains("FermixVecI64"));
    assert!(FERMIX_STD_HEADER.contains("FermixArenaCompaction"));
    assert!(FERMIX_STD_SOURCE.contains("fermix_arena_compact"));
    assert!(!FERMIX_STD_SOURCE.contains("memset("));

    let expected_symbols = [
        "fermix_trap",
        "fermix_vec_i64_new",
        "fermix_vec_i64_with_capacity",
        "fermix_vec_i64_push",
        "fermix_vec_i64_pop",
        "fermix_vec_i64_get",
        "fermix_vec_i64_set",
        "fermix_vec_i64_len",
        "fermix_vec_i64_free",
        "fermix_vec_f64_new",
        "fermix_vec_f64_with_capacity",
        "fermix_vec_f64_push",
        "fermix_vec_f64_pop",
        "fermix_vec_f64_get",
        "fermix_vec_f64_set",
        "fermix_vec_f64_len",
        "fermix_vec_f64_free",
        "fermix_str_from_cstr",
        "fermix_str_len",
        "fermix_str_push_cstr",
        "fermix_str_eq",
        "fermix_str_contains",
        "fermix_str_as_cstr",
        "fermix_str_free",
        "fermix_hashmap_i64_new",
        "fermix_hashmap_i64_insert",
        "fermix_hashmap_i64_get",
        "fermix_hashmap_i64_remove",
        "fermix_hashmap_i64_len",
        "fermix_hashmap_i64_free",
        "fermix_arena_new",
        "fermix_arena_alloc",
        "fermix_arena_get",
        "fermix_arena_set",
        "fermix_arena_remove",
        "fermix_arena_live_count",
        "fermix_arena_capacity",
        "fermix_arena_compact",
        "fermix_arena_compaction_free",
        "fermix_arena_free",
        "fermix_uninit_buf_alloc_uninit",
        "fermix_uninit_buf_write_slice",
        "fermix_uninit_buf_len_init",
        "fermix_uninit_buf_read_byte",
        "fermix_uninit_buf_reset",
        "fermix_uninit_buf_free",
        "fermix_io_write_file",
        "fermix_io_read_file",
        "fermix_io_println_str",
        "fermix_io_println_i64",
        "fermix_io_println_f64",
        "fermix_os_time_ns",
        "fermix_os_env_get",
    ];

    for sym in expected_symbols {
        assert!(
            FERMIX_STD_HEADER.contains(sym),
            "runtime/fermix_std.h missing `{sym}`"
        );
        assert!(
            FERMIX_STD_PRELUDE.contains(sym),
            "std/prelude.fmx missing `{sym}`"
        );
    }
    assert!(FERMIX_STD_PRELUDE.contains("using (IO)"));
    assert!(!FERMIX_STD_PRELUDE.contains("*const "));
    assert!(!FERMIX_STD_PRELUDE.contains("*mut "));
    assert!(FERMIX_STD_PRELUDE.contains("*var "));
}

#[test]
fn abi_layouts_match_lp64_c23_expectations() {
    let target = TargetAbi::x86_64_sysv();
    let handle = fermix_handle_abi_layout(&target).expect("FermixHandle layout");
    assert_eq!(handle.size, 8);
    assert_eq!(handle.align, 4);
    assert_eq!(handle.fields[0].offset, 0);
    assert_eq!(handle.fields[1].offset, 4);

    for name in [
        "FermixVecI64",
        "FermixVecF64",
        "FermixStr",
        "FermixUninitBuf",
    ] {
        let layout = fermix_buffer_abi_layout(name, &target).expect("buffer layout");
        assert_eq!(layout.size, 24, "{name} size");
        assert_eq!(layout.align, 8, "{name} align");
        assert_eq!(layout.fields[0].offset, 0);
        assert_eq!(layout.fields[1].offset, 8);
        assert_eq!(layout.fields[2].offset, 16);
    }
}

#[test]
fn build_static_runtime_produces_valid_archive() {
    let out_dir = fresh_temp_dir("archive");
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");
    assert!(archive.is_file(), "libfermix_std.a must exist");
    let meta = fs::metadata(&archive).expect("archive metadata");
    assert!(meta.len() > 0, "libfermix_std.a must be non-empty");
    let _ = fs::remove_dir_all(&out_dir);
}

#[cfg(unix)]
#[test]
fn build_static_runtime_links_into_shared_library() {
    let out_dir = fresh_temp_dir("shared_lib");
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");

    let lib_c = out_dir.join("shared_wrapper.c");
    let lib_so = out_dir.join("libshared_wrapper.so");
    let lib_src = r#"
#include "fermix_std.h"

int64_t fermix_shared_smoke(void) {
    FermixVecI64 v = fermix_vec_i64_new();
    fermix_vec_i64_push(&v, 20);
    fermix_vec_i64_push(&v, 22);
    int64_t sum = fermix_vec_i64_get(&v, 0) + fermix_vec_i64_get(&v, 1);
    fermix_vec_i64_free(&v);

    int64_t s = fmx_str_from_cstr("pic");
    int64_t len = fmx_str_len(s);
    fmx_str_free(s);
    return sum + len;
}
"#;
    fs::write(&lib_c, lib_src).expect("write shared_wrapper.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-shared")
        .arg("-fPIC")
        .arg("-I")
        .arg(&out_dir)
        .arg(&lib_c)
        .arg(&archive)
        .arg("-pthread")
        .arg("-o")
        .arg(&lib_so);

    let compile_out = cc.output().expect("compile shared library");
    assert!(
        compile_out.status.success(),
        "shared library linking libfermix_std.a failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(
        compile_out.stderr.is_empty(),
        "expected zero compiler warnings, got:\n{}",
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(lib_so.is_file(), "libshared_wrapper.so must exist");

    let driver_c = out_dir.join("shared_driver.c");
    let driver_bin = out_dir.join("shared_driver");
    let driver_src = r#"
#include <stdint.h>

extern int64_t fermix_shared_smoke(void);

int main(void) {
    return fermix_shared_smoke() == 45 ? 0 : 1;
}
"#;
    fs::write(&driver_c, driver_src).expect("write shared_driver.c");

    let mut link_cc = Command::new(&compiler);
    configure_compiler_env(&mut link_cc, &compiler);
    link_cc
        .args(C23_STRICT_FLAGS)
        .arg(&driver_c)
        .arg("-L")
        .arg(&out_dir)
        .arg("-lshared_wrapper")
        .arg(format!("-Wl,-rpath,{}", out_dir.display()))
        .arg("-o")
        .arg(&driver_bin);

    let link_out = link_cc.output().expect("compile shared_driver");
    assert!(
        link_out.status.success(),
        "shared_driver compilation failed:\nstderr:\n{}",
        String::from_utf8_lossy(&link_out.stderr),
    );

    let run_out = Command::new(&driver_bin)
        .output()
        .expect("run shared_driver");
    assert!(
        run_out.status.success(),
        "shared_driver failed ({})",
        run_out.status
    );

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn end_to_end_c23_runtime_driver_passes_all_suites() {
    let out_dir = fresh_temp_dir("e2e");
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");

    let io_test_file = out_dir.join("roundtrip_io.txt");
    let driver_c = out_dir.join("driver.c");
    let driver_bin = out_dir.join("driver");

    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void test_vec_i64_and_f64(void) {
    constexpr size_t N = 10000;

    FermixVecI64 vi = fermix_vec_i64_new();
    assert(fermix_vec_i64_len(&vi) == 0);
    for (size_t i = 0; i < N; ++i) {
        fermix_vec_i64_push(&vi, (int64_t)(i * 3 - 7));
    }
    assert(fermix_vec_i64_len(&vi) == N);
    assert(fermix_vec_i64_cap(&vi) >= N);

    for (size_t i = 0; i < N; ++i) {
        assert(fermix_vec_i64_get(&vi, i) == (int64_t)(i * 3 - 7));
    }
    fermix_vec_i64_set(&vi, 1234, 999999);
    assert(fermix_vec_i64_get(&vi, 1234) == 999999);

    for (size_t i = N; i > 0; --i) {
        int64_t popped = fermix_vec_i64_pop(&vi);
        int64_t expected = ((i - 1) == 1234) ? 999999 : (int64_t)((i - 1) * 3 - 7);
        assert(popped == expected);
    }
    assert(fermix_vec_i64_len(&vi) == 0);
    fermix_vec_i64_free(&vi);

    FermixVecF64 vf = fermix_vec_f64_with_capacity(16);
    assert(fermix_vec_f64_cap(&vf) == 16);
    for (size_t i = 0; i < N; ++i) {
        fermix_vec_f64_push(&vf, (double)i * 0.25 + 1.5);
    }
    assert(fermix_vec_f64_len(&vf) == N);
    for (size_t i = 0; i < N; ++i) {
        double got = fermix_vec_f64_get(&vf, i);
        double expected = (double)i * 0.25 + 1.5;
        assert(fabs(got - expected) < 1e-12);
    }
    fermix_vec_f64_set(&vf, 5000, -42.5);
    assert(fabs(fermix_vec_f64_get(&vf, 5000) - (-42.5)) < 1e-12);

    for (size_t i = N; i > 0; --i) {
        double popped = fermix_vec_f64_pop(&vf);
        double expected = ((i - 1) == 5000) ? -42.5 : ((double)(i - 1) * 0.25 + 1.5);
        assert(fabs(popped - expected) < 1e-12);
    }
    assert(fermix_vec_f64_len(&vf) == 0);
    fermix_vec_f64_free(&vf);
}

static void test_str(void) {
    FermixStr s = fermix_str_from_cstr("Hello, ");
    fermix_str_push_cstr(&s, "Fermix ");
    fermix_str_push_cstr(&s, "C23 \xCF\x80!");

    FermixStr expected = fermix_str_from_cstr("Hello, Fermix C23 \xCF\x80!");
    FermixStr different = fermix_str_from_cstr("Hello, World!");

    assert(fermix_str_eq(&s, &expected));
    assert(!fermix_str_eq(&s, &different));
    assert(fermix_str_len(&s) == strlen("Hello, Fermix C23 \xCF\x80!"));
    assert(fermix_str_contains(&s, "Fermix C23"));
    assert(fermix_str_contains(&s, "\xCF\x80"));
    assert(!fermix_str_contains(&s, "Rust"));
    assert(strcmp(fermix_str_as_cstr(&s), "Hello, Fermix C23 \xCF\x80!") == 0);

    fermix_str_free(&s);
    fermix_str_free(&expected);
    fermix_str_free(&different);
}

static void test_hashmap_i64(void) {
    constexpr int64_t N = 5000;
    FermixHashMapI64 m = fermix_hashmap_i64_new();
    assert(fermix_hashmap_i64_len(&m) == 0);

    for (int64_t k = 0; k < N; ++k) {
        bool inserted = fermix_hashmap_i64_insert(&m, k * 13 - 25000, k * k + 1);
        assert(inserted);
    }
    assert(fermix_hashmap_i64_len(&m) == (size_t)N);

    /* Update existing keys */
    for (int64_t k = 0; k < N; k += 5) {
        bool inserted = fermix_hashmap_i64_insert(&m, k * 13 - 25000, -(k + 1));
        assert(!inserted);
    }
    assert(fermix_hashmap_i64_len(&m) == (size_t)N);

    for (int64_t k = 0; k < N; ++k) {
        int64_t val = 0;
        assert(fermix_hashmap_i64_get(&m, k * 13 - 25000, &val));
        int64_t expected = (k % 5 == 0) ? -(k + 1) : (k * k + 1);
        assert(val == expected);
    }

    /* Remove half of the keys */
    for (int64_t k = 0; k < N; k += 2) {
        assert(fermix_hashmap_i64_remove(&m, k * 13 - 25000));
        assert(!fermix_hashmap_i64_remove(&m, k * 13 - 25000));
    }
    assert(fermix_hashmap_i64_len(&m) == (size_t)(N / 2));

    for (int64_t k = 0; k < N; ++k) {
        int64_t val = 0;
        bool found = fermix_hashmap_i64_get(&m, k * 13 - 25000, &val);
        if (k % 2 == 0) {
            assert(!found);
        } else {
            assert(found);
            int64_t expected = (k % 5 == 0) ? -(k + 1) : (k * k + 1);
            assert(val == expected);
        }
    }

    fermix_hashmap_i64_free(&m);
}

static void test_arena_compaction(void) {
    constexpr size_t TOTAL = 1000;
    constexpr size_t TO_DELETE = 750;
    constexpr size_t EXPECTED_LIVE = TOTAL - TO_DELETE;

    FermixArena arena = fermix_arena_new();
    FermixHandle handles[TOTAL];

    for (size_t i = 0; i < TOTAL; ++i) {
        handles[i] = fermix_arena_alloc(&arena, (int64_t)(i * 100 + 7));
    }
    assert(fermix_arena_live_count(&arena) == TOTAL);
    size_t pre_cap = fermix_arena_capacity(&arena);
    assert(pre_cap >= TOTAL);

    /* Delete 750 out of 1000 (75%): delete every item where (i % 4 != 0) */
    size_t deleted = 0;
    for (size_t i = 0; i < TOTAL; ++i) {
        if (i % 4 != 0) {
            assert(fermix_arena_remove(&arena, handles[i]));
            deleted++;
        }
    }
    assert(deleted == TO_DELETE);
    assert(fermix_arena_live_count(&arena) == EXPECTED_LIVE);

    /* Verify all 750 stale handles safely return false, and 250 live handles match */
    for (size_t i = 0; i < TOTAL; ++i) {
        int64_t val = 0;
        if (i % 4 != 0) {
            assert(!fermix_arena_get(&arena, handles[i], &val));
            assert(!fermix_arena_set(&arena, handles[i], 123));
            assert(!fermix_arena_remove(&arena, handles[i]));
        } else {
            assert(fermix_arena_get(&arena, handles[i], &val));
            assert(val == (int64_t)(i * 100 + 7));
        }
    }

    /* Compact the arena */
    FermixArenaCompaction comp = fermix_arena_compact(&arena);
    size_t post_cap = fermix_arena_capacity(&arena);
    assert(fermix_arena_live_count(&arena) == EXPECTED_LIVE);
    assert(comp.count == EXPECTED_LIVE);
    assert(comp.old_capacity == pre_cap);
    assert(comp.new_capacity == EXPECTED_LIVE);
    assert(post_cap == EXPECTED_LIVE);
    assert(post_cap < pre_cap);
    assert(comp.reclaimed_slots == pre_cap - post_cap);

    /* All pre-compaction handles are cleanly invalidated */
    for (size_t i = 0; i < TOTAL; ++i) {
        int64_t val = 0;
        assert(!fermix_arena_get(&arena, handles[i], &val));
    }

    /* Every remapped handle reads back its exact payload */
    for (size_t r = 0; r < comp.count; ++r) {
        FermixHandle old_h = comp.remaps[r].old_handle;
        FermixHandle new_h = comp.remaps[r].new_handle;
        int64_t val = 0;
        assert(fermix_arena_get(&arena, new_h, &val));
        assert(val == (int64_t)((size_t)old_h.index * 100 + 7));
        assert(fermix_arena_set(&arena, new_h, val + 1));
        assert(fermix_arena_get(&arena, new_h, &val));
        assert(val == (int64_t)((size_t)old_h.index * 100 + 8));
    }

    printf(
        "ARENA_METRICS: alloc=%zu deleted=%zu live=%zu old_cap=%zu new_cap=%zu reclaimed=%zu\n",
        TOTAL,
        deleted,
        fermix_arena_live_count(&arena),
        comp.old_capacity,
        comp.new_capacity,
        comp.reclaimed_slots
    );

    fermix_arena_compaction_free(&comp);
    fermix_arena_free(&arena);
}

static void test_uninit_buf(void) {
    FermixUninitBuf buf = fermix_uninit_buf_alloc_uninit(64);
    assert(fermix_uninit_buf_cap(&buf) == 64);
    assert(fermix_uninit_buf_len_init(&buf) == 0);

    const uint8_t part1[] = { 0xDE, 0xAD, 0xBE, 0xEF };
    const uint8_t part2[] = { 0x10, 0x20, 0x30 };
    assert(fermix_uninit_buf_write_slice(&buf, part1, sizeof(part1)));
    assert(fermix_uninit_buf_write_slice(&buf, part2, sizeof(part2)));
    assert(fermix_uninit_buf_len_init(&buf) == 7);

    assert(fermix_uninit_buf_read_byte(&buf, 0) == 0xDE);
    assert(fermix_uninit_buf_read_byte(&buf, 3) == 0xEF);
    assert(fermix_uninit_buf_read_byte(&buf, 6) == 0x30);

    /* Writing past capacity must fail cleanly without modifying len_init */
    uint8_t too_big[64] = { 0 };
    assert(!fermix_uninit_buf_write_slice(&buf, too_big, sizeof(too_big)));
    assert(fermix_uninit_buf_len_init(&buf) == 7);

    /* Reset without zero-fill and reuse */
    fermix_uninit_buf_reset(&buf);
    assert(fermix_uninit_buf_len_init(&buf) == 0);
    assert(fermix_uninit_buf_write_slice(&buf, part2, sizeof(part2)));
    assert(fermix_uninit_buf_len_init(&buf) == 3);
    assert(fermix_uninit_buf_read_byte(&buf, 0) == 0x10);

    fermix_uninit_buf_free(&buf);
}

static void test_io_and_os(const char *path) {
    const char *payload = "Fermix C23 IO roundtrip\nLine 2: 42\n";
    assert(fermix_io_write_file(path, payload, strlen(payload)));

    bool ok = false;
    FermixStr read_back = fermix_io_read_file(path, &ok);
    assert(ok);
    assert(fermix_str_len(&read_back) == strlen(payload));
    assert(strcmp(fermix_str_as_cstr(&read_back), payload) == 0);

    fermix_io_println_str(&read_back);
    fermix_io_println_i64(-1234567890123LL);
    fermix_io_println_f64(3.141592653589793);
    fermix_str_free(&read_back);

    /* Monotonic clock check */
    uint64_t t0 = fermix_os_time_ns();
    volatile uint64_t sink = 0;
    for (uint64_t i = 0; i < 100000; ++i) {
        sink += i;
    }
    (void)sink;
    uint64_t t1 = fermix_os_time_ns();
    assert(t0 > 0);
    assert(t1 >= t0);

    /* Environment variable lookup */
    bool found = false;
    FermixStr env_val = fermix_os_env_get("FERMIX_STD_TEST_ENV", &found);
    assert(found);
    assert(strcmp(fermix_str_as_cstr(&env_val), "fermix_c23_ok") == 0);
    fermix_str_free(&env_val);

    bool missing = true;
    FermixStr none = fermix_os_env_get("FERMIX_STD_NONEXISTENT_VAR_99999", &missing);
    assert(!missing);
    assert(fermix_str_len(&none) == 0);
    fermix_str_free(&none);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    test_vec_i64_and_f64();
    test_str();
    test_hashmap_i64();
    test_arena_compaction();
    test_uninit_buf();
    test_io_and_os(argv[1]);
    return 0;
}
"#;

    fs::write(&driver_c, driver_src).expect("write driver.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-I")
        .arg(&out_dir)
        .arg(&driver_c)
        .arg(&archive)
        .arg("-lm")
        .arg("-o")
        .arg(&driver_bin);

    let compile_out = cc.output().expect("invoke C23 compiler for driver");
    assert!(
        compile_out.status.success(),
        "driver C23 compilation failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(
        compile_out.stderr.is_empty(),
        "expected zero compiler warnings, got:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&driver_bin)
        .arg(&io_test_file)
        .env("FERMIX_STD_TEST_ENV", "fermix_c23_ok")
        .output()
        .expect("run C23 test driver");

    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        run_out.status.success(),
        "C23 driver failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        run_out.status
    );
    assert!(
        stdout.contains(
            "ARENA_METRICS: alloc=1000 deleted=750 live=250 old_cap=1024 new_cap=250 reclaimed=774"
        ),
        "unexpected arena metrics in stdout:\n{stdout}"
    );

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn bounds_checked_traps_abort_cleanly() {
    let out_dir = fresh_temp_dir("trap");
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");

    let trap_c = out_dir.join("trap_driver.c");
    let trap_bin = out_dir.join("trap_driver");

    let trap_src = r#"
#include "fermix_std.h"

int main(void) {
    FermixVecI64 v = fermix_vec_i64_new();
    fermix_vec_i64_push(&v, 42);
    (void)fermix_vec_i64_get(&v, 5);
    return 0;
}
"#;
    fs::write(&trap_c, trap_src).expect("write trap_driver.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-I")
        .arg(&out_dir)
        .arg(&trap_c)
        .arg(&archive)
        .arg("-o")
        .arg(&trap_bin);

    let compile_out = cc.output().expect("compile trap_driver.c");
    assert!(
        compile_out.status.success(),
        "trap_driver compilation failed:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&trap_bin).output().expect("run trap_driver");
    assert!(
        !run_out.status.success(),
        "out-of-bounds vector access must trap and abort"
    );
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(
        stderr.contains("fermix runtime trap: FermixVecI64 index out of bounds"),
        "expected trap diagnostic on stderr, got: {stderr}"
    );

    let _ = fs::remove_dir_all(&out_dir);
}

fn compile_and_run_c23_driver(
    tag: &str,
    driver_src: &str,
    args: &[String],
) -> std::process::Output {
    let out_dir = fresh_temp_dir(tag);
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");

    let driver_c = out_dir.join("driver.c");
    let driver_bin = out_dir.join("driver");
    fs::write(&driver_c, driver_src).expect("write driver.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-I")
        .arg(&out_dir)
        .arg(&driver_c)
        .arg(&archive)
        .arg("-o")
        .arg(&driver_bin);

    let compile_out = cc.output().expect("invoke C23 compiler for driver");
    assert!(
        compile_out.status.success(),
        "{tag} C23 compilation failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(
        compile_out.stderr.is_empty(),
        "{tag} expected zero compiler warnings, got:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&driver_bin)
        .args(args)
        .output()
        .expect("run C23 test driver");

    let _ = fs::remove_dir_all(&out_dir);
    run_out
}

#[test]
fn stage1_prelude_and_header_cover_all_new_symbols() {
    let stage1_symbols = [
        "fermix_os_init_args",
        "fermix_os_argc",
        "fermix_os_argv",
        "fermix_os_exec",
        "fermix_os_getenv",
        "fmx_str_new",
        "fmx_str_from_cstr",
        "fmx_str_len",
        "fmx_str_byte_at",
        "fmx_str_push_byte",
        "fmx_str_push_cstr",
        "fmx_str_push_i64",
        "fmx_str_push_handle",
        "fmx_str_eq_cstr",
        "fmx_str_eq",
        "fmx_str_slice",
        "fmx_str_as_cstr",
        "fmx_str_free",
        "fmx_file_read",
        "fmx_file_write",
        "fmx_ast_new",
        "fmx_ast_push",
        "fmx_ast_tag",
        "fmx_ast_a",
        "fmx_ast_b",
        "fmx_ast_c",
        "fmx_ast_free",
    ];

    for sym in stage1_symbols {
        assert!(
            FERMIX_STD_HEADER.contains(sym),
            "runtime/fermix_std.h missing `{sym}`"
        );
        assert!(
            FERMIX_STD_SOURCE.contains(sym),
            "runtime/fermix_std.c missing `{sym}`"
        );
        assert!(
            FERMIX_STD_PRELUDE.contains(sym),
            "std/prelude.fmx missing `{sym}`"
        );
    }
}

#[test]
fn stage1_os_args_and_exec_primitives() {
    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <string.h>

int main(int argc, char **argv) {
    /* Before init_args, argc is 0 and argv returns "" */
    assert(fermix_os_argc() == 0);
    assert(strcmp(fermix_os_argv(0), "") == 0);

    fermix_os_init_args(argc, argv);
    assert(fermix_os_argc() == 4);
    assert(strcmp(fermix_os_argv(1), "--emit") == 0);
    assert(strcmp(fermix_os_argv(2), "stage1.c") == 0);
    assert(strcmp(fermix_os_argv(3), "-O2") == 0);

    /* Out-of-bounds indices must safely return "" */
    assert(strcmp(fermix_os_argv(-1), "") == 0);
    assert(strcmp(fermix_os_argv(4), "") == 0);
    assert(strcmp(fermix_os_argv(999), "") == 0);

    /* Subprocess execution normalized exit status */
    assert(fermix_os_exec(nullptr) == -1);
    assert(fermix_os_exec("exit 0") == 0);
    assert(fermix_os_exec("exit 7") == 7);
    assert(fermix_os_exec("exit 42") == 42);

    return 0;
}
"#;

    let args = vec![
        "--emit".to_string(),
        "stage1.c".to_string(),
        "-O2".to_string(),
    ];
    let run_out = compile_and_run_c23_driver("stage1_os", driver_src, &args);
    assert!(
        run_out.status.success(),
        "stage1_os driver failed ({}):\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}

#[test]
fn stage1_handle_str_and_file_io_primitives() {
    let io_dir = fresh_temp_dir("stage1_file_io");
    let test_file = io_dir.join("stage1_roundtrip.fmx");
    let missing_file = io_dir.join("does_not_exist_999.fmx");

    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <limits.h>
#include <string.h>

int main(int argc, char **argv) {
    assert(argc == 3);
    const char *file_path = argv[1];
    const char *missing_path = argv[2];

    /* Construction & pushing */
    int64_t s = fmx_str_new();
    assert(s > 0);
    assert(fmx_str_len(s) == 0);
    assert(fmx_str_byte_at(s, 0) == -1);
    assert(fmx_str_byte_at(s, -1) == -1);
    assert(strcmp(fmx_str_as_cstr(s), "") == 0);

    fmx_str_push_cstr(s, "fn main() -> i64 { return ");
    fmx_str_push_i64(s, -42);
    fmx_str_push_byte(s, ';');
    fmx_str_push_byte(s, ' ');
    fmx_str_push_byte(s, '}');
    assert(fmx_str_eq_cstr(s, "fn main() -> i64 { return -42; }") == 1);
    assert(fmx_str_eq_cstr(s, "different") == 0);

    /* Byte access including high-bit UTF-8 byte */
    int64_t hi = fmx_str_from_cstr("\xCF\x80");
    assert(fmx_str_len(hi) == 2);
    assert(fmx_str_byte_at(hi, 0) == 0xCF);
    assert(fmx_str_byte_at(hi, 1) == 0x80);
    assert(fmx_str_byte_at(hi, 2) == -1);

    /* Slicing (normal, clamped, empty) */
    int64_t kw = fmx_str_slice(s, 0, 2);
    assert(fmx_str_eq_cstr(kw, "fn") == 1);
    int64_t ident = fmx_str_slice(s, 3, 7);
    assert(fmx_str_eq_cstr(ident, "main") == 1);
    int64_t clamped = fmx_str_slice(s, -5, 2);
    assert(fmx_str_eq(kw, clamped) == 1);
    int64_t empty_slice = fmx_str_slice(s, 10, 5);
    assert(fmx_str_len(empty_slice) == 0);

    /* Handle append including self-append */
    int64_t dup = fmx_str_from_cstr("ab");
    fmx_str_push_handle(dup, dup);
    assert(fmx_str_eq_cstr(dup, "abab") == 1);
    fmx_str_push_handle(dup, ident);
    assert(fmx_str_eq_cstr(dup, "ababmain") == 1);

    /* Edge integer formatting */
    int64_t num = fmx_str_new();
    fmx_str_push_i64(num, 0);
    fmx_str_push_byte(num, ',');
    fmx_str_push_i64(num, INT64_MAX);
    assert(fmx_str_eq_cstr(num, "0,9223372036854775807") == 1);

    /* File write & read via string handles */
    assert(fmx_file_write(file_path, s) == 0);
    int64_t loaded = fmx_file_read(file_path);
    assert(loaded > 0);
    assert(fmx_str_eq(s, loaded) == 1);
    assert(strcmp(fmx_str_as_cstr(loaded), fmx_str_as_cstr(s)) == 0);

    /* Non-existent file & invalid handle checks */
    assert(fmx_file_read(missing_path) == -1);
    assert(fmx_file_write(file_path, -1) == -1);
    assert(fmx_file_write(nullptr, s) == -1);

    /* Free and reuse slot */
    fmx_str_free(kw);
    assert(fmx_str_len(kw) == 0);
    assert(fmx_str_eq_cstr(kw, "fn") == 0);
    int64_t reused = fmx_str_from_cstr("reused");
    assert(reused == kw);
    assert(fmx_str_eq_cstr(reused, "reused") == 1);

    fmx_str_free(reused);
    fmx_str_free(s);
    fmx_str_free(hi);
    fmx_str_free(ident);
    fmx_str_free(clamped);
    fmx_str_free(empty_slice);
    fmx_str_free(dup);
    fmx_str_free(num);
    fmx_str_free(loaded);
    return 0;
}
"#;

    let args = vec![
        test_file.to_string_lossy().into_owned(),
        missing_file.to_string_lossy().into_owned(),
    ];
    let run_out = compile_and_run_c23_driver("stage1_str_io", driver_src, &args);
    let _ = fs::remove_dir_all(&io_dir);
    assert!(
        run_out.status.success(),
        "stage1_str_io driver failed ({}):\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}

#[test]
fn stage1_recursive_ast_arena_primitives() {
    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>

enum AstTag {
    AST_INT = 1,
    AST_ADD = 2,
    AST_SUB = 3,
    AST_MUL = 4,
    AST_IF  = 5,
};

static int64_t eval_ast(int64_t arena, int64_t node_id) {
    int64_t tag = fmx_ast_tag(arena, node_id);
    switch (tag) {
        case AST_INT:
            return fmx_ast_a(arena, node_id);
        case AST_ADD:
            return eval_ast(arena, fmx_ast_a(arena, node_id))
                 + eval_ast(arena, fmx_ast_b(arena, node_id));
        case AST_SUB:
            return eval_ast(arena, fmx_ast_a(arena, node_id))
                 - eval_ast(arena, fmx_ast_b(arena, node_id));
        case AST_MUL:
            return eval_ast(arena, fmx_ast_a(arena, node_id))
                 * eval_ast(arena, fmx_ast_b(arena, node_id));
        case AST_IF: {
            int64_t cond = eval_ast(arena, fmx_ast_a(arena, node_id));
            return (cond != 0)
                ? eval_ast(arena, fmx_ast_b(arena, node_id))
                : eval_ast(arena, fmx_ast_c(arena, node_id));
        }
        default:
            assert(false && "unexpected AST tag");
            return 0;
    }
}

int main(void) {
    int64_t arena = fmx_ast_new();
    assert(arena > 0);

    /* Build: if (1) then ((10 + 20) * (7 - 2)) + (-8) else 999 */
    int64_t n10 = fmx_ast_push(arena, AST_INT, 10, 0, 0);
    int64_t n20 = fmx_ast_push(arena, AST_INT, 20, 0, 0);
    int64_t add1 = fmx_ast_push(arena, AST_ADD, n10, n20, 0);

    int64_t n7 = fmx_ast_push(arena, AST_INT, 7, 0, 0);
    int64_t n2 = fmx_ast_push(arena, AST_INT, 2, 0, 0);
    int64_t sub1 = fmx_ast_push(arena, AST_SUB, n7, n2, 0);

    int64_t mul1 = fmx_ast_push(arena, AST_MUL, add1, sub1, 0);
    int64_t neg8 = fmx_ast_push(arena, AST_INT, -8, 0, 0);
    int64_t then_expr = fmx_ast_push(arena, AST_ADD, mul1, neg8, 0);

    int64_t cond_true = fmx_ast_push(arena, AST_INT, 1, 0, 0);
    int64_t else_expr = fmx_ast_push(arena, AST_INT, 999, 0, 0);
    int64_t root = fmx_ast_push(arena, AST_IF, cond_true, then_expr, else_expr);

    assert(n10 == 0);
    assert(root == 11);
    assert(fmx_ast_tag(arena, root) == AST_IF);
    assert(fmx_ast_a(arena, root) == cond_true);
    assert(fmx_ast_b(arena, root) == then_expr);
    assert(fmx_ast_c(arena, root) == else_expr);
    assert(eval_ast(arena, root) == 142);

    /* Exercise dynamic growth past initial capacity (32) with deep left-leaning chain */
    int64_t acc = fmx_ast_push(arena, AST_INT, 0, 0, 0);
    for (int64_t i = 1; i <= 100; ++i) {
        int64_t lit = fmx_ast_push(arena, AST_INT, i, 0, 0);
        acc = fmx_ast_push(arena, AST_ADD, acc, lit, 0);
    }
    assert(eval_ast(arena, acc) == 5050);

    /* Out-of-bounds and invalid arena checks */
    assert(fmx_ast_tag(arena, -1) == -1);
    assert(fmx_ast_tag(arena, 99999) == -1);
    assert(fmx_ast_a(arena, 99999) == -1);
    assert(fmx_ast_b(arena, 99999) == -1);
    assert(fmx_ast_c(arena, 99999) == -1);
    assert(fmx_ast_push(-1, AST_INT, 1, 0, 0) == -1);

    /* Free and verify reuse */
    fmx_ast_free(arena);
    assert(fmx_ast_tag(arena, 0) == -1);

    int64_t arena2 = fmx_ast_new();
    assert(arena2 == arena);
    int64_t leaf = fmx_ast_push(arena2, AST_INT, 77, 0, 0);
    assert(leaf == 0);
    assert(eval_ast(arena2, leaf) == 77);
    fmx_ast_free(arena2);

    return 0;
}
"#;

    let run_out = compile_and_run_c23_driver("stage1_ast", driver_src, &[]);
    assert!(
        run_out.status.success(),
        "stage1_ast driver failed ({}):\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}

#[test]
fn fermix_os_getenv_returns_value_or_empty_string() {
    let out_dir = fresh_temp_dir("os_getenv");
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");

    let driver_c = out_dir.join("driver.c");
    let driver_bin = out_dir.join("driver");
    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <string.h>

int main(void) {
    assert(strcmp(fermix_os_getenv(nullptr), "") == 0);
    assert(strcmp(fermix_os_getenv("FERMIX_OS_GETENV_UNSET_987654321"), "") == 0);
    assert(strcmp(fermix_os_getenv("FERMIX_OS_GETENV_TEST"), "/tmp/custom-cc") == 0);
    return 0;
}
"#;
    fs::write(&driver_c, driver_src).expect("write driver.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-I")
        .arg(&out_dir)
        .arg(&driver_c)
        .arg(&archive)
        .arg("-o")
        .arg(&driver_bin);

    let compile_out = cc.output().expect("invoke C23 compiler for os_getenv");
    assert!(
        compile_out.status.success(),
        "os_getenv C23 compilation failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(
        compile_out.stderr.is_empty(),
        "os_getenv expected zero compiler warnings, got:\n{}",
        String::from_utf8_lossy(&compile_out.stderr),
    );

    let run_out = Command::new(&driver_bin)
        .env("FERMIX_OS_GETENV_TEST", "/tmp/custom-cc")
        .env_remove("FERMIX_OS_GETENV_UNSET_987654321")
        .output()
        .expect("run os_getenv driver");

    let _ = fs::remove_dir_all(&out_dir);
    assert!(
        run_out.status.success(),
        "os_getenv driver failed ({}):\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}

#[test]
fn adr12_c23_flags_include_fwrapv_and_concurrency_symbols_covered() {
    assert!(
        C23_STRICT_FLAGS.contains(&"-fwrapv"),
        "C23_STRICT_FLAGS must include -fwrapv for defined wrapping signed integer semantics"
    );

    let concurrency_symbols = [
        "fmx_atomic_new",
        "fmx_atomic_load",
        "fmx_atomic_store",
        "fmx_atomic_fetch_add",
        "fmx_atomic_cas",
        "fmx_atomic_free",
        "fmx_mutex_new",
        "fmx_mutex_lock_get",
        "fmx_mutex_set_unlock",
        "fmx_mutex_with_add",
        "fmx_mutex_free",
        "fmx_chan_new",
        "fmx_chan_send",
        "fmx_chan_recv",
        "fmx_chan_close",
        "fmx_chan_free",
        "fmx_thread_spawn_i64",
        "fmx_thread_join",
    ];

    for sym in concurrency_symbols {
        assert!(
            FERMIX_STD_HEADER.contains(sym),
            "runtime/fermix_std.h missing `{sym}`"
        );
        assert!(
            FERMIX_STD_SOURCE.contains(sym),
            "runtime/fermix_std.c missing `{sym}`"
        );
        assert!(
            FERMIX_STD_PRELUDE.contains(sym),
            "std/prelude.fmx missing `{sym}`"
        );
    }
}

#[test]
fn adr12_multithreaded_concurrency_primitives_exact_sums() {
    let out_dir = fresh_temp_dir("adr12_concurrency");
    let archive = build_static_runtime(&out_dir).expect("build_static_runtime should succeed");

    let driver_c = out_dir.join("driver.c");
    let driver_bin = out_dir.join("driver");
    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <stdint.h>

static constexpr int64_t NUM_THREADS = 4;
static constexpr int64_t ITERS_PER_THREAD = 2000;

static int64_t g_atomic = 0;
static int64_t g_cas_atomic = 0;
static int64_t g_mutex_add = 0;
static int64_t g_mutex_manual = 0;
static int64_t g_chan = 0;

static void worker_fn(int64_t worker_id) {
    int64_t weight = worker_id + 1;
    for (int64_t i = 0; i < ITERS_PER_THREAD; ++i) {
        (void)fmx_atomic_fetch_add(g_atomic, 1);

        /* CAS loop adding 2 */
        for (;;) {
            int64_t cur = fmx_atomic_load(g_cas_atomic);
            if (fmx_atomic_cas(g_cas_atomic, cur, cur + 2) == 1) {
                break;
            }
        }

        (void)fmx_mutex_with_add(g_mutex_add, weight);

        int64_t prev = fmx_mutex_lock_get(g_mutex_manual);
        fmx_mutex_set_unlock(g_mutex_manual, prev + 3);

        int64_t sent = fmx_chan_send(g_chan, weight);
        assert(sent == 1);
    }
}

int main(void) {
    g_atomic = fmx_atomic_new(10);
    assert(fmx_atomic_load(g_atomic) == 10);
    fmx_atomic_store(g_atomic, 0);
    assert(fmx_atomic_load(g_atomic) == 0);
    assert(fmx_atomic_cas(g_atomic, 99, 1) == 0);

    g_cas_atomic = fmx_atomic_new(0);
    g_mutex_add = fmx_mutex_new(0);
    g_mutex_manual = fmx_mutex_new(0);
    g_chan = fmx_chan_new(8);

    int64_t tids[NUM_THREADS];
    for (int64_t t = 0; t < NUM_THREADS; ++t) {
        tids[t] = fmx_thread_spawn_i64(worker_fn, t);
        assert(tids[t] != 0);
    }

    int64_t total_msgs = NUM_THREADS * ITERS_PER_THREAD;
    int64_t chan_sum = 0;
    for (int64_t i = 0; i < total_msgs; ++i) {
        int64_t v = fmx_chan_recv(g_chan);
        assert(v >= 1 && v <= NUM_THREADS);
        chan_sum += v;
    }

    for (int64_t t = 0; t < NUM_THREADS; ++t) {
        assert(fmx_thread_join(tids[t]) == 0);
    }

    /* Expected sums across 4 threads (weights 1+2+3+4 = 10) */
    assert(fmx_atomic_load(g_atomic) == NUM_THREADS * ITERS_PER_THREAD);
    assert(fmx_atomic_load(g_cas_atomic) == NUM_THREADS * ITERS_PER_THREAD * 2);
    assert(fmx_mutex_with_add(g_mutex_add, 0) == 10 * ITERS_PER_THREAD);
    assert(fmx_mutex_with_add(g_mutex_manual, 0) == NUM_THREADS * ITERS_PER_THREAD * 3);
    assert(chan_sum == 10 * ITERS_PER_THREAD);

    /* Channel close semantics */
    fmx_chan_close(g_chan);
    assert(fmx_chan_send(g_chan, 42) == 0);
    assert(fmx_chan_recv(g_chan) == 0);

    /* Capacity clamping (< 1 -> 1) */
    int64_t small_ch = fmx_chan_new(0);
    assert(fmx_chan_send(small_ch, 777) == 1);
    fmx_chan_close(small_ch);
    assert(fmx_chan_recv(small_ch) == 777);
    assert(fmx_chan_recv(small_ch) == 0);
    fmx_chan_free(small_ch);

    /* Free all resources (including null-handle no-ops) */
    fmx_chan_free(g_chan);
    fmx_mutex_free(g_mutex_manual);
    fmx_mutex_free(g_mutex_add);
    fmx_atomic_free(g_cas_atomic);
    fmx_atomic_free(g_atomic);
    fmx_chan_free(0);
    fmx_mutex_free(0);
    fmx_atomic_free(0);
    assert(fmx_thread_join(0) == -1);

    return 0;
}
"#;
    fs::write(&driver_c, driver_src).expect("write driver.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-I")
        .arg(&out_dir)
        .arg(&driver_c)
        .arg(&archive);
    #[cfg(unix)]
    cc.arg("-pthread");
    cc.arg("-o").arg(&driver_bin);

    let compile_out = cc
        .output()
        .expect("invoke C23 compiler for adr12_concurrency");
    assert!(
        compile_out.status.success(),
        "adr12_concurrency C23 compilation failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(
        compile_out.stderr.is_empty(),
        "adr12_concurrency expected zero compiler warnings, got:\n{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&driver_bin)
        .output()
        .expect("run adr12_concurrency driver");
    let _ = fs::remove_dir_all(&out_dir);
    assert!(
        run_out.status.success(),
        "adr12_concurrency driver failed ({}):\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}

#[test]
fn c23_str_push_i64_and_handle_idempotency() {
    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <limits.h>
#include <stdint.h>
#include <string.h>

int main(void) {
    /* fermix_str_push_i64 formatting */
    FermixStr s = fermix_str_from_cstr("vals=");
    fermix_str_push_i64(&s, 0);
    fermix_str_push_cstr(&s, ",");
    fermix_str_push_i64(&s, -42);
    fermix_str_push_cstr(&s, ",");
    fermix_str_push_i64(&s, INT64_MAX);
    fermix_str_push_cstr(&s, ",");
    fermix_str_push_i64(&s, INT64_MIN);
    assert(
        strcmp(
            fermix_str_as_cstr(&s),
            "vals=0,-42,9223372036854775807,-9223372036854775808"
        ) == 0
    );
    assert(fermix_str_len(&s) == strlen("vals=0,-42,9223372036854775807,-9223372036854775808"));
    fermix_str_free(&s);
    fermix_str_free(&s);

    /* Idempotency on <= 0 handles */
    fmx_atomic_free(0);
    fmx_atomic_free(-1);
    fmx_atomic_free(-999);

    fmx_mutex_free(0);
    fmx_mutex_free(-1);
    fmx_mutex_free(-999);

    fmx_chan_free(0);
    fmx_chan_free(-1);
    fmx_chan_free(-999);

    assert(fmx_thread_join(0) == -1);
    assert(fmx_thread_join(-1) == -1);
    assert(fmx_thread_join(-999) == -1);

    return 0;
}
"#;

    let run_out = compile_and_run_c23_driver("str_push_i64_idempotent", driver_src, &[]);
    assert!(
        run_out.status.success(),
        "str_push_i64_idempotent driver failed ({}):\nstdout:\n{}\nstderr:\n{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}

#[test]
fn safe_raii_std_modules_embed_and_encapsulate_ffi() {
    assert!(FERMIX_STD_HEADER.contains("fermix_str_push_i64"));
    assert!(FERMIX_STD_SOURCE.contains("fermix_str_push_i64"));
    assert!(FERMIX_STD_PRELUDE.contains("fermix_str_push_i64"));

    // std/sync.fmx: encapsulated extern "C", zero using(FFI) leakage, typed spawn_* workers
    assert!(
        !FERMIX_STD_SYNC.contains("pub extern \"C\""),
        "std/sync.fmx must keep extern \"C\" declarations private"
    );
    assert!(
        !FERMIX_STD_SYNC.contains("using(FFI)")
            && !FERMIX_STD_SYNC.contains("using (FFI)")
            && !FERMIX_STD_SYNC.contains("Spawn, FFI"),
        "std/sync.fmx public APIs must not leak using(FFI)"
    );
    for typed_spawn in [
        "pub fn spawn_atomic(worker: fn(let AtomicI64) -> unit, let a: AtomicI64) -> JoinHandle using(Spawn)",
        "pub fn spawn_mutex(worker: fn(let MutexI64) -> unit, let m: MutexI64) -> JoinHandle using(Spawn)",
        "pub fn spawn_chan(worker: fn(let ChannelI64) -> unit, let ch: ChannelI64) -> JoinHandle using(Spawn)",
        "pub fn spawn_i64(worker: fn(i64) -> unit, arg: i64) -> JoinHandle using(Spawn)",
    ] {
        assert!(
            FERMIX_STD_SYNC.contains(typed_spawn),
            "std/sync.fmx missing strongly typed spawn signature `{typed_spawn}`"
        );
    }
    for expected in [
        "pub struct AtomicI64",
        "impl Drop for AtomicI64",
        "pub fn atomic_new",
        "pub fn atomic_load",
        "pub fn atomic_store",
        "pub fn atomic_fetch_add",
        "pub fn atomic_cas",
        "pub struct MutexGuardI64",
        "impl Drop for MutexGuardI64",
        "pub fn mutex_guard_get",
        "pub fn mutex_guard_set",
        "pub fn mutex_guard_unlock",
        "pub struct MutexI64",
        "impl Drop for MutexI64",
        "pub fn mutex_new",
        "pub fn mutex_lock",
        "pub fn mutex_with_add",
        "pub struct ChannelI64",
        "impl Drop for ChannelI64",
        "pub fn chan_new",
        "pub fn chan_send",
        "pub fn chan_recv",
        "pub fn chan_close",
        "pub struct JoinHandle",
        "impl Drop for JoinHandle",
        "pub fn join_handle_join",
        "pub fn spawn_atomic",
        "pub fn spawn_mutex",
        "pub fn spawn_chan",
        "pub fn spawn_i64",
    ] {
        assert!(
            FERMIX_STD_SYNC.contains(expected),
            "std/sync.fmx missing `{expected}`"
        );
    }

    // std/collections.fmx: encapsulated extern "C", zero using(FFI) leakage, direct pointer fields (non-Send), RAII Drop
    assert!(
        !FERMIX_STD_COLLECTIONS.contains("pub extern \"C\""),
        "std/collections.fmx must keep extern \"C\" declarations private"
    );
    assert!(
        !FERMIX_STD_COLLECTIONS.contains("using(FFI)")
            && !FERMIX_STD_COLLECTIONS.contains("using (FFI)"),
        "std/collections.fmx public APIs must not leak using(FFI)"
    );
    for expected in [
        "pub struct SafeString",
        "data: *var i8",
        "impl Drop for SafeString",
        "pub fn string_new",
        "pub fn string_from_cstr",
        "pub fn string_push_cstr",
        "pub fn string_push_i64",
        "pub fn string_len",
        "pub fn string_as_cstr",
        "pub struct VecI64",
        "data: *var i64",
        "impl Drop for VecI64",
        "pub fn vec_i64_new",
        "pub fn vec_i64_push",
        "pub fn vec_i64_pop",
        "pub fn vec_i64_get",
        "pub fn vec_i64_set",
        "pub fn vec_i64_len",
    ] {
        assert!(
            FERMIX_STD_COLLECTIONS.contains(expected),
            "std/collections.fmx missing `{expected}`"
        );
    }
}

#[test]
fn concurrency_safe_example_has_zero_raw_ffi_and_zero_manual_free() {
    let example_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/concurrency_safe.fmx");
    let src = fs::read_to_string(&example_path).expect("read examples/concurrency_safe.fmx");

    assert!(src.contains("std/sync.fmx"), "must import std/sync.fmx");
    assert!(
        src.contains("std/collections.fmx"),
        "must import std/collections.fmx"
    );
    assert!(
        !src.contains("raw(FFI)"),
        "business code in examples/concurrency_safe.fmx must contain zero raw(FFI) blocks"
    );
    assert!(
        !src.contains("raw (FFI)"),
        "business code in examples/concurrency_safe.fmx must contain zero raw (FFI) blocks"
    );
    assert!(
        !src.contains("extern \"C\""),
        "business code in examples/concurrency_safe.fmx must contain zero extern \"C\" declarations"
    );
    assert!(
        !src.contains("_free("),
        "business code in examples/concurrency_safe.fmx must contain zero manual *_free calls"
    );
    assert!(
        src.contains("using(Spawn)"),
        "main must declare using(Spawn)"
    );
    assert!(
        src.contains("MutexGuardI64"),
        "must exercise MutexGuardI64 RAII"
    );
    assert!(src.contains("JoinHandle"), "must exercise JoinHandle RAII");
    assert!(src.contains("SafeString"), "must exercise SafeString RAII");
    assert!(
        !src.contains("using(FFI)") && !src.contains("using (FFI)") && !src.contains("Spawn, FFI"),
        "business code in examples/concurrency_safe.fmx must have zero using(FFI) leakage"
    );
    assert!(
        !src.contains("as *void"),
        "business code in examples/concurrency_safe.fmx must have zero `as *void` type erasure"
    );
}

#[test]
fn asan_ownership_lifecycle_safe_string_vec_mutex_zero_leaks_and_double_frees() {
    let out_dir = fresh_temp_dir("asan_lifecycle");
    let header_path = out_dir.join("fermix_std.h");
    let runtime_c = out_dir.join("fermix_std.c");
    let driver_c = out_dir.join("asan_driver.c");
    let driver_bin = out_dir.join("asan_driver");

    fs::write(&header_path, FERMIX_STD_HEADER).expect("write fermix_std.h");
    fs::write(&runtime_c, FERMIX_STD_SOURCE).expect("write fermix_std.c");

    let driver_src = r#"
#include "fermix_std.h"

#include <assert.h>
#include <stdint.h>
#include <string.h>

/* Exercises single-owner move semantics + deterministic Drop lifecycle for
 * SafeString (FermixStr), VecI64 (FermixVecI64), and MutexI64 (fmx_mutex_*).
 * Compiled with -fsanitize=address,undefined + leak detection: any double-free,
 * use-after-free, or memory leak fails immediately. */
int main(void) {
    /* 1. SafeString lifecycle: create -> mutate -> move ownership -> single drop */
    FermixStr s1 = fermix_str_new();
    fermix_str_push_cstr(&s1, "fermix-move-only:");
    fermix_str_push_i64(&s1, 42);
    /* Move ownership from s1 to s2 (s1 is invalidated, never dropped) */
    FermixStr s2 = s1;
    s1 = (FermixStr){ .data = nullptr, .len = 0, .cap = 0 };
    fermix_str_push_cstr(&s2, "-ok");
    assert(strcmp(fermix_str_as_cstr(&s2), "fermix-move-only:42-ok") == 0);
    fermix_str_free(&s2);

    /* 2. VecI64 lifecycle: create -> push -> move ownership -> mutate -> single drop */
    FermixVecI64 v1 = fermix_vec_i64_new();
    for (int64_t i = 0; i < 64; ++i) {
        fermix_vec_i64_push(&v1, i * 10);
    }
    FermixVecI64 v2 = v1;
    v1 = (FermixVecI64){ .data = nullptr, .len = 0, .cap = 0 };
    assert(fermix_vec_i64_len(&v2) == 64);
    assert(fermix_vec_i64_get(&v2, 63) == 630);
    fermix_vec_i64_set(&v2, 0, 999);
    assert(fermix_vec_i64_get(&v2, 0) == 999);
    fermix_vec_i64_free(&v2);

    /* 3. MutexI64 lifecycle: create -> lock/update/unlock -> move handle -> single drop */
    int64_t m1 = fmx_mutex_new(10);
    assert(m1 > 0);
    int64_t cur = fmx_mutex_lock_get(m1);
    assert(cur == 10);
    fmx_mutex_set_unlock(m1, cur + 5);
    int64_t m2 = m1;
    m1 = 0;
    assert(fmx_mutex_with_add(m2, 27) == 42);
    fmx_mutex_free(m2);

    return 0;
}
"#;
    fs::write(&driver_c, driver_src).expect("write asan_driver.c");

    let compiler = find_c23_compiler();
    let mut cc = Command::new(&compiler);
    configure_compiler_env(&mut cc, &compiler);
    cc.args(C23_STRICT_FLAGS)
        .arg("-fsanitize=address,undefined")
        .arg("-fno-omit-frame-pointer")
        .arg("-I")
        .arg(&out_dir)
        .arg(&runtime_c)
        .arg(&driver_c);
    #[cfg(unix)]
    cc.arg("-pthread");
    cc.arg("-o").arg(&driver_bin);

    let compile_out = cc
        .output()
        .expect("compile ASan ownership lifecycle driver");
    assert!(
        compile_out.status.success(),
        "ASan lifecycle C23 compilation failed:
stdout:
{}
stderr:
{}",
        String::from_utf8_lossy(&compile_out.stdout),
        String::from_utf8_lossy(&compile_out.stderr),
    );
    assert!(
        compile_out.stderr.is_empty(),
        "ASan lifecycle expected zero compiler warnings, got:
{}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let run_out = Command::new(&driver_bin)
        .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
        .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
        .output()
        .expect("run ASan ownership lifecycle driver");
    let _ = fs::remove_dir_all(&out_dir);
    assert!(
        run_out.status.success(),
        "ASan ownership lifecycle driver failed ({}):
stdout:
{}
stderr:
{}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );
}
