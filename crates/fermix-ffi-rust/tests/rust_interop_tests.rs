use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use fermix_abi::{
    AbiType, AbiVersion, EnumDef, EnumVariantDef, FERMIX_VWT_MAGIC, FieldDef, PrimitiveType,
    StructDef, StructResilience, TargetAbi, compute_enum_layout, compute_frozen_layout,
};
use fermix_ffi_rust::{
    BindgenError, ExportManifest, ExportedFn, ExportedParam, FermixFunction, FermixModuleSpec,
    FermixParam, MvsMode, RustBindgenConfig, emit_c23_header, emit_fermix_extern_declarations,
    export_function_symbol, export_struct_align_symbol, export_struct_field_offset_symbol,
    export_struct_size_symbol, generate_rust_bindings,
};

fn cc_command() -> Command {
    let cc = std::env::var("CC").unwrap_or_else(|_| "gcc".to_string());
    let parts: Vec<&str> = cc.split_whitespace().collect();
    if let Some((first, rest)) = parts.split_first() {
        let mut cmd = Command::new(first);
        cmd.args(rest);
        cmd
    } else {
        Command::new("gcc")
    }
}

fn rustc_bin() -> String {
    std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string())
}

fn make_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn collect_rlibs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rlibs(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rlib") {
            out.push(path);
        }
    }
}

fn find_fermix_ffi_rust_rlib() -> (PathBuf, Vec<PathBuf>) {
    let exe = std::env::current_exe().expect("current_exe");
    // Locate the Cargo profile directory (e.g. `<target_dir>/debug`) across both
    // classic `<target>/debug/deps` and Cargo 1.100+ `<target>/debug/build/<pkg>/<hash>/out`.
    let mut search_root = exe.parent().expect("exe parent").to_path_buf();
    for ancestor in exe.ancestors() {
        if ancestor
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "debug" || n == "release")
        {
            search_root = ancestor.to_path_buf();
            break;
        }
    }

    let mut rlibs = Vec::new();
    collect_rlibs(&search_root, &mut rlibs);

    let ffi_rlib = rlibs
        .iter()
        .find(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n == "libfermix_ffi_rust.rlib" || n.starts_with("libfermix_ffi_rust-")
            })
        })
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "could not locate libfermix_ffi_rust.rlib under {}",
                search_root.display()
            )
        });

    let mut dep_dirs = Vec::new();
    for p in &rlibs {
        if let Some(parent) = p.parent() {
            let pb = parent.to_path_buf();
            if !dep_dirs.contains(&pb) {
                dep_dirs.push(pb);
            }
        }
    }
    (ffi_rlib, dep_dirs)
}

fn ld_library_path_with(extra: &Path) -> String {
    match std::env::var("LD_LIBRARY_PATH") {
        Ok(existing) if !existing.is_empty() => format!("{}:{existing}", extra.display()),
        _ => extra.display().to_string(),
    }
}

#[test]
fn e2e_rust_calling_fermix_abi_c23_library() {
    let target = TargetAbi::host();
    let tmp = make_temp_dir("fermix_ffi_rust_e2e_c23_to_rust");

    // 1. Define a frozen struct (with internal padding) and a resilient struct (with private fields).
    let vec2_def = StructDef {
        module: "bank::core".to_string(),
        name: "Vec2".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("tag", AbiType::Primitive(PrimitiveType::U8)),
            FieldDef::public("x", AbiType::Primitive(PrimitiveType::F64)),
            FieldDef::public("y", AbiType::Primitive(PrimitiveType::F64)),
        ],
    };
    let vec2_layout = compute_frozen_layout(&vec2_def, &target).expect("vec2 frozen layout");

    let account_def = StructDef {
        module: "bank::core".to_string(),
        name: "Account".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![
            FieldDef::private("audit_magic", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::private("salt", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
        ],
    };

    let scale_fn = FermixFunction::new(
        "bank::core",
        "scale_vec2",
        AbiVersion::V1_0,
        vec![
            FermixParam::inout_param("v", AbiType::FrozenStruct(vec2_layout.clone())),
            FermixParam::sink_param("factor", AbiType::Primitive(PrimitiveType::F64)),
        ],
        AbiType::Primitive(PrimitiveType::F64),
    );
    let dot_fn = FermixFunction::new(
        "bank::core",
        "vec2_dot",
        AbiVersion::V1_0,
        vec![
            FermixParam::let_param("a", AbiType::FrozenStruct(vec2_layout.clone())),
            FermixParam::let_param("b", AbiType::FrozenStruct(vec2_layout)),
        ],
        AbiType::Primitive(PrimitiveType::F64),
    );
    let deposit_fn = FermixFunction::new(
        "bank::core",
        "account_deposit",
        AbiVersion::V1_0,
        vec![
            FermixParam::inout_param(
                "acct",
                AbiType::ResilientRef {
                    module: "bank::core".to_string(),
                    name: "Account".to_string(),
                },
            ),
            FermixParam::sink_param("amount", AbiType::Primitive(PrimitiveType::I64)),
        ],
        AbiType::Primitive(PrimitiveType::I64),
    );
    let destroy_count_fn = FermixFunction::new(
        "bank::core",
        "get_destroy_count",
        AbiVersion::V1_0,
        vec![],
        AbiType::Primitive(PrimitiveType::U64),
    );

    let spec = FermixModuleSpec {
        module: "bank::core".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![vec2_def, account_def],
        enums: vec![],
        functions: vec![
            scale_fn.clone(),
            dot_fn.clone(),
            deposit_fn.clone(),
            destroy_count_fn.clone(),
        ],
    };

    let generated = generate_rust_bindings(
        &spec,
        &RustBindgenConfig {
            target,
            emit_vwt_runtime: true,
            emit_layout_assertions: true,
            module_doc: None,
        },
    )
    .expect("generate rust bindings");

    let vwt = &generated.value_witness_tables[0];
    assert_eq!(vwt.magic, FERMIX_VWT_MAGIC);
    assert_eq!(vwt.size, 32);
    assert_eq!(vwt.align, 8);

    // 2. Write and compile the real C23 shared library implementing the Fermix ABI.
    let c_src = format!(
        r#"
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef struct Vec2 {{
    uint8_t tag;
    double x;
    double y;
}} Vec2;

_Static_assert(sizeof(Vec2) == 24, "Vec2 size");
_Static_assert(offsetof(Vec2, tag) == 0, "Vec2.tag offset");
_Static_assert(offsetof(Vec2, x) == 8, "Vec2.x offset");
_Static_assert(offsetof(Vec2, y) == 16, "Vec2.y offset");

typedef struct AccountStorage {{
    uint64_t audit_magic;
    uint64_t id;
    uint64_t salt;
    int64_t balance;
}} AccountStorage;

_Static_assert(sizeof(AccountStorage) == 32, "AccountStorage size");

typedef struct FermixValueWitnessTable {{
    uint32_t magic;
    uint16_t abi_major;
    uint16_t abi_minor;
    size_t size;
    size_t stride;
    size_t align;
    uint32_t flags;
    void (*init_default)(void*);
    void (*init_with_copy)(void*, const void*);
    void (*assign_with_copy)(void*, const void*);
    void (*destroy)(void*);
    void (*init_with_take)(void*, void*);
    void (*assign_with_take)(void*, void*);
}} FermixValueWitnessTable;

static uint64_t g_destroy_count = 0;

void {init_default}(void* dst) {{
    AccountStorage* a = (AccountStorage*)dst;
    a->audit_magic = 0xCAFEBABEULL;
    a->id = 0;
    a->salt = 0x1337ULL;
    a->balance = 100;
}}

void {init_with_copy}(void* dst, const void* src) {{
    memcpy(dst, src, sizeof(AccountStorage));
}}

void {assign_with_copy}(void* dst, const void* src) {{
    memcpy(dst, src, sizeof(AccountStorage));
}}

void {destroy}(void* ptr) {{
    AccountStorage* a = (AccountStorage*)ptr;
    a->audit_magic = 0;
    a->balance = 0;
    g_destroy_count += 1;
}}

void {init_with_take}(void* dst, void* src) {{
    memcpy(dst, src, sizeof(AccountStorage));
    AccountStorage* s = (AccountStorage*)src;
    s->audit_magic = 0;
    s->balance = 0;
}}

void {assign_with_take}(void* dst, void* src) {{
    if (dst == src) {{
        return;
    }}
    {destroy}(dst);
    {init_with_take}(dst, src);
}}

static const FermixValueWitnessTable ACCOUNT_VWT = {{
    .magic = 0x464D5831u,
    .abi_major = 1,
    .abi_minor = 0,
    .size = sizeof(AccountStorage),
    .stride = sizeof(AccountStorage),
    .align = _Alignof(AccountStorage),
    .flags = 0xDu,
    .init_default = {init_default},
    .init_with_copy = {init_with_copy},
    .assign_with_copy = {assign_with_copy},
    .destroy = {destroy},
    .init_with_take = {init_with_take},
    .assign_with_take = {assign_with_take},
}};

const FermixValueWitnessTable* {vwt_sym}(void) {{
    return &ACCOUNT_VWT;
}}

uint64_t {get_id}(const void* self_ptr) {{
    return ((const AccountStorage*)self_ptr)->id;
}}

void {set_id}(void* self_ptr, uint64_t val) {{
    ((AccountStorage*)self_ptr)->id = val;
}}

int64_t {get_balance}(const void* self_ptr) {{
    return ((const AccountStorage*)self_ptr)->balance;
}}

void {set_balance}(void* self_ptr, int64_t val) {{
    ((AccountStorage*)self_ptr)->balance = val;
}}

double {scale_sym}(Vec2* v, double factor) {{
    v->x *= factor;
    v->y *= factor;
    return v->x + v->y;
}}

double {dot_sym}(const Vec2* a, const Vec2* b) {{
    return a->x * b->x + a->y * b->y;
}}

int64_t {deposit_sym}(void* acct, int64_t amount) {{
    AccountStorage* a = (AccountStorage*)acct;
    a->balance += amount;
    return a->balance;
}}

uint64_t {destroy_count_sym}(void) {{
    return g_destroy_count;
}}
"#,
        init_default = vwt.init_default_symbol,
        init_with_copy = vwt.init_with_copy_symbol,
        assign_with_copy = vwt.assign_with_copy_symbol,
        destroy = vwt.destroy_symbol,
        init_with_take = vwt.init_with_take_symbol,
        assign_with_take = vwt.assign_with_take_symbol,
        vwt_sym = vwt.vwt_symbol,
        get_id = vwt.public_fields[0].getter_symbol,
        set_id = vwt.public_fields[0].setter_symbol,
        get_balance = vwt.public_fields[1].getter_symbol,
        set_balance = vwt.public_fields[1].setter_symbol,
        scale_sym = scale_fn.mangled_symbol(),
        dot_sym = dot_fn.mangled_symbol(),
        deposit_sym = deposit_fn.mangled_symbol(),
        destroy_count_sym = destroy_count_fn.mangled_symbol(),
    );

    let c_path = tmp.join("fermix_bank.c");
    let so_path = tmp.join("libfermix_bank.so");
    fs::write(&c_path, c_src).expect("write fermix_bank.c");

    let gcc_out = cc_command()
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .args([
            "-std=c23", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror", "-o",
        ])
        .arg(&so_path)
        .arg(&c_path)
        .output()
        .expect("invoke C23 compiler");
    assert!(
        gcc_out.status.success(),
        "C23 compiler failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&gcc_out.stdout),
        String::from_utf8_lossy(&gcc_out.stderr)
    );

    // 3. Write generated bindings and a zero-unsafe Rust caller binary.
    let bindings_path = tmp.join("bindings.rs");
    fs::write(&bindings_path, &generated.source).expect("write bindings.rs");

    let caller_rs = r#"
mod bindings;

#[forbid(unsafe_code)]
fn run_safe_client() {
    use bindings::{Account, FERMIX_VWT_MAGIC, Vec2, account_deposit, get_destroy_count, scale_vec2, vec2_dot};

    let mut v = Vec2 { tag: 7, x: 3.0, y: 4.0 };
    let sum = scale_vec2(&mut v, 2.5);
    let other = Vec2 { tag: 1, x: 2.0, y: -1.0 };
    let dot = vec2_dot(&v, &other);

    let (magic, rsize, ralign, orig_id, orig_bal, clone_bal) = {
        let mut acct = Account::new();
        assert_eq!(acct.vwt_magic(), FERMIX_VWT_MAGIC);
        assert_eq!(acct.abi_version(), (1, 0));
        acct.set_id(42);
        let new_bal = account_deposit(&mut acct, 500);
        assert_eq!(new_bal, 600);

        let mut cloned = acct.clone();
        let c_bal = account_deposit(&mut cloned, 50);
        (
            acct.vwt_magic(),
            acct.runtime_size(),
            acct.runtime_align(),
            acct.id(),
            acct.balance(),
            c_bal,
        )
    };

    let destroys = get_destroy_count();
    println!(
        "vec=({},{:.1},{:.1}) sum={:.1} dot={:.1} magic=0x{:08X} size={} align={} id={} bal={} clone_bal={} destroys={}",
        v.tag, v.x, v.y, sum, dot, magic, rsize, ralign, orig_id, orig_bal, clone_bal, destroys
    );
}

fn main() {
    run_safe_client();
}
"#;
    let main_rs_path = tmp.join("main.rs");
    let bin_path = tmp.join("rust_caller");
    fs::write(&main_rs_path, caller_rs).expect("write main.rs");

    let rustc_out = Command::new(rustc_bin())
        .args([
            "--edition",
            "2024",
            "-D",
            "warnings",
            "-L",
            &format!("native={}", tmp.display()),
            "-l",
            "dylib=fermix_bank",
            "-C",
            &format!("link-arg=-Wl,-rpath,{}", tmp.display()),
            "-o",
        ])
        .arg(&bin_path)
        .arg(&main_rs_path)
        .output()
        .expect("invoke rustc");
    assert!(
        rustc_out.status.success(),
        "rustc failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rustc_out.stdout),
        String::from_utf8_lossy(&rustc_out.stderr)
    );

    // 4. Execute the Rust binary and assert exact runtime output.
    let run_out = Command::new(&bin_path)
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .output()
        .expect("run rust_caller");
    assert!(
        run_out.status.success(),
        "rust_caller failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );

    let stdout = String::from_utf8_lossy(&run_out.stdout).trim().to_string();
    assert_eq!(
        stdout,
        "vec=(7,7.5,10.0) sum=17.5 dot=5.0 magic=0x464D5831 size=32 align=8 id=42 bal=600 clone_bal=650 destroys=2"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn e2e_c23_calling_rust_cdylib_via_fermix_export() {
    let target = TargetAbi::host();
    let tmp = make_temp_dir("fermix_ffi_rust_e2e_rust_to_c23");

    // 1. Define the Rust export manifest and emit .fmx + .h files.
    let body_def = StructDef {
        module: "physics".to_string(),
        name: "Body".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("id", AbiType::Primitive(PrimitiveType::U32)),
            FieldDef::public("mass", AbiType::Primitive(PrimitiveType::F64)),
            FieldDef::public("vx", AbiType::Primitive(PrimitiveType::F64)),
            FieldDef::public("vy", AbiType::Primitive(PrimitiveType::F64)),
        ],
    };
    let body_layout = compute_frozen_layout(&body_def, &target).expect("body layout");

    let manifest = ExportManifest {
        module: "physics".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![body_def],
        functions: vec![
            ExportedFn {
                name: "apply_impulse".to_string(),
                params: vec![
                    ExportedParam::inout_param("body", AbiType::FrozenStruct(body_layout.clone())),
                    ExportedParam::sink_param("jx", AbiType::Primitive(PrimitiveType::F64)),
                    ExportedParam::sink_param("jy", AbiType::Primitive(PrimitiveType::F64)),
                ],
                return_ty: AbiType::Primitive(PrimitiveType::F64),
            },
            ExportedFn {
                name: "kinetic_energy".to_string(),
                params: vec![ExportedParam::let_param(
                    "body",
                    AbiType::FrozenStruct(body_layout),
                )],
                return_ty: AbiType::Primitive(PrimitiveType::F64),
            },
        ],
    };

    let fermix_decl = emit_fermix_extern_declarations(&manifest, &target).expect("emit .fmx");
    assert!(fermix_decl.contains("export module physics abi(\"1.0\");"));
    assert!(fermix_decl.contains("pub frozen struct Body"));
    assert!(fermix_decl.contains("@link_name(\"fermix_v1__physics__apply_impulse\")"));
    assert!(
        fermix_decl
            .contains("pub fn apply_impulse(inout body: Body, sink jx: f64, sink jy: f64) -> f64;")
    );
    assert!(fermix_decl.contains("@link_name(\"fermix_v1__physics__kinetic_energy\")"));
    assert!(fermix_decl.contains("pub fn kinetic_energy(let body: Body) -> f64;"));

    let c23_header = emit_c23_header(&manifest, &target).expect("emit .h");
    let header_path = tmp.join("physics.h");
    fs::write(&header_path, &c23_header).expect("write physics.h");

    // 2. Compile a real Rust cdylib using fermix_ffi_rust::fermix_export!.
    let rust_cdylib_src = r#"
fermix_ffi_rust::fermix_export! {
    module "physics";

    pub struct Body {
        pub id: u32,
        pub mass: f64,
        pub vx: f64,
        pub vy: f64,
    }

    pub unsafe fn apply_impulse(body: *mut Body, jx: f64, jy: f64) -> f64 {
        let b = unsafe { &mut *body };
        b.vx += jx / b.mass;
        b.vy += jy / b.mass;
        (b.vx * b.vx + b.vy * b.vy).sqrt()
    }

    pub unsafe fn kinetic_energy(body: *const Body) -> f64 {
        let b = unsafe { &*body };
        0.5 * b.mass * (b.vx * b.vx + b.vy * b.vy)
    }
}
"#;
    let rust_lib_path = tmp.join("physics_lib.rs");
    let rust_so_path = tmp.join("libphysics_rust.so");
    fs::write(&rust_lib_path, rust_cdylib_src).expect("write physics_lib.rs");

    let (rlib_path, dep_dirs) = find_fermix_ffi_rust_rlib();
    let mut rustc_cmd = Command::new(rustc_bin());
    rustc_cmd.args([
        "--edition",
        "2024",
        "--crate-type",
        "cdylib",
        "-D",
        "warnings",
    ]);
    for dir in &dep_dirs {
        rustc_cmd
            .arg("-L")
            .arg(format!("dependency={}", dir.display()));
    }
    let rustc_out = rustc_cmd
        .arg("--extern")
        .arg(format!("fermix_ffi_rust={}", rlib_path.display()))
        .arg("-o")
        .arg(&rust_so_path)
        .arg(&rust_lib_path)
        .output()
        .expect("invoke rustc cdylib");
    assert!(
        rustc_out.status.success(),
        "rustc cdylib failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rustc_out.stdout),
        String::from_utf8_lossy(&rustc_out.stderr)
    );

    // 3. Compile a real C23 caller with GCC 15 linking the Rust cdylib.
    let c_caller_src = r#"
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include "physics.h"

static uint64_t f64_bits(double x) {
    uint64_t bits = 0;
    memcpy(&bits, &x, sizeof(bits));
    return bits;
}

int main(void) {
    if (fermix_v1__physics__Body__size() != sizeof(Body)) return 10;
    if (fermix_v1__physics__Body__align() != _Alignof(Body)) return 11;
    if (fermix_v1__physics__Body__offset_id() != offsetof(Body, id)) return 12;
    if (fermix_v1__physics__Body__offset_mass() != offsetof(Body, mass)) return 13;
    if (fermix_v1__physics__Body__offset_vx() != offsetof(Body, vx)) return 14;
    if (fermix_v1__physics__Body__offset_vy() != offsetof(Body, vy)) return 15;

    Body b = { .id = 9, .mass = 2.0, .vx = 0.0, .vy = 0.0 };
    double speed = fermix_v1__physics__apply_impulse(&b, 6.0, 8.0);
    double ke = fermix_v1__physics__kinetic_energy(&b);

    printf(
        "id=%u vx=%.1f vy=%.1f speed=%.1f(0x%016llx) ke=%.1f(0x%016llx)\n",
        b.id,
        b.vx,
        b.vy,
        speed,
        (unsigned long long)f64_bits(speed),
        ke,
        (unsigned long long)f64_bits(ke)
    );
    return 0;
}
"#;
    let c_caller_path = tmp.join("caller.c");
    let c_bin_path = tmp.join("c_caller");
    fs::write(&c_caller_path, c_caller_src).expect("write caller.c");

    let gcc_out = cc_command()
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            &tmp.display().to_string(),
            "-L",
            &tmp.display().to_string(),
            "-Wl,-rpath",
            &tmp.display().to_string(),
            "-o",
        ])
        .arg(&c_bin_path)
        .arg(&c_caller_path)
        .arg("-lphysics_rust")
        .output()
        .expect("invoke C23 caller compiler");
    assert!(
        gcc_out.status.success(),
        "C23 caller compiler failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&gcc_out.stdout),
        String::from_utf8_lossy(&gcc_out.stderr)
    );

    // 4. Execute the C23 binary and verify exact bit-identical IEEE-754 output.
    let run_out = Command::new(&c_bin_path)
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .output()
        .expect("run c_caller");
    assert!(
        run_out.status.success(),
        "c_caller failed (code {:?}):\nstdout: {}\nstderr: {}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );

    let expected_speed_bits = 5.0_f64.to_bits();
    let expected_ke_bits = 25.0_f64.to_bits();
    let expected = format!(
        "id=9 vx=3.0 vy=4.0 speed=5.0(0x{expected_speed_bits:016x}) ke=25.0(0x{expected_ke_bits:016x})"
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout).trim().to_string();
    assert_eq!(stdout, expected);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mvs_mode_and_layout_safety_assertions() {
    let target = TargetAbi::x86_64_sysv();

    let packet_def = StructDef {
        module: "net::wire".to_string(),
        name: "Packet".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("tag", AbiType::Primitive(PrimitiveType::U8)),
            FieldDef::public("timestamp", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::public("flags", AbiType::Primitive(PrimitiveType::U16)),
            FieldDef::public("crc", AbiType::Primitive(PrimitiveType::U32)),
            FieldDef::public("tail", AbiType::Primitive(PrimitiveType::U8)),
        ],
    };
    let packet_layout = compute_frozen_layout(&packet_def, &target).expect("packet layout");
    assert_eq!(packet_layout.size, 32);
    assert_eq!(packet_layout.align, 8);

    let process_fn = FermixFunction::new(
        "net::wire",
        "process_packet",
        AbiVersion::V1_0,
        vec![
            FermixParam::let_param("hdr", AbiType::FrozenStruct(packet_layout.clone())),
            FermixParam::inout_param("dst", AbiType::FrozenStruct(packet_layout.clone())),
            FermixParam::sink_param("owned", AbiType::FrozenStruct(packet_layout)),
        ],
        AbiType::Primitive(PrimitiveType::U32),
    );

    let spec = FermixModuleSpec {
        module: "net::wire".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![packet_def],
        enums: vec![],
        functions: vec![process_fn.clone()],
    };

    let generated = generate_rust_bindings(
        &spec,
        &RustBindgenConfig {
            target,
            emit_vwt_runtime: false,
            emit_layout_assertions: true,
            module_doc: None,
        },
    )
    .expect("generate bindings");

    let src = &generated.source;

    // Verify frozen struct derives & compile-time size/align/offset assertions.
    assert!(src.contains("#[repr(C)]"));
    assert!(src.contains("#[derive(Debug, Clone, Copy, PartialEq)]"));
    assert!(src.contains("assert!(core::mem::size_of::<Packet>() == 32);"));
    assert!(src.contains("assert!(core::mem::align_of::<Packet>() == 8);"));
    assert!(src.contains("assert!(core::mem::offset_of!(Packet, tag) == 0);"));
    assert!(src.contains("assert!(core::mem::offset_of!(Packet, timestamp) == 8);"));
    assert!(src.contains("assert!(core::mem::offset_of!(Packet, flags) == 16);"));
    assert!(src.contains("assert!(core::mem::offset_of!(Packet, crc) == 20);"));
    assert!(src.contains("assert!(core::mem::offset_of!(Packet, tail) == 24);"));

    // Verify MVS mode mapping: Let -> &T (*const T), Inout -> &mut T (*mut T), Sink -> T (T).
    assert!(
        src.contains("pub fn process_packet(hdr: &Packet, dst: &mut Packet, owned: Packet) -> u32")
    );
    assert!(src.contains(&format!(
        "pub(super) fn {}(hdr: *const super::Packet, dst: *mut super::Packet, owned: super::Packet) -> u32;",
        process_fn.mangled_symbol()
    )));
    assert!(src.contains("hdr as *const Packet, dst as *mut Packet, owned"));

    // Verify symbol helper determinism matches fermix_export! naming contract.
    assert_eq!(
        export_function_symbol("physics", "kinetic_energy"),
        "fermix_v1__physics__kinetic_energy"
    );
    assert_eq!(
        export_struct_size_symbol("physics", "Body"),
        "fermix_v1__physics__Body__size"
    );
    assert_eq!(
        export_struct_align_symbol("physics", "Body"),
        "fermix_v1__physics__Body__align"
    );
    assert_eq!(
        export_struct_field_offset_symbol("physics", "Body", "vx"),
        "fermix_v1__physics__Body__offset_vx"
    );

    // Verify invalid frozen struct embedding a resilient struct is rejected cleanly.
    let bad_spec = FermixModuleSpec {
        module: "bad".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![StructDef {
            module: "bad".to_string(),
            name: "BadFrozen".to_string(),
            resilience: StructResilience::Frozen,
            fields: vec![FieldDef::public(
                "inner",
                AbiType::ResilientRef {
                    module: "bank".to_string(),
                    name: "Account".to_string(),
                },
            )],
        }],
        enums: vec![],
        functions: vec![],
    };
    let err = generate_rust_bindings(&bad_spec, &RustBindgenConfig::default()).unwrap_err();
    assert!(matches!(err, BindgenError::Layout(_)));

    // Verify MVS mode keywords.
    assert_eq!(MvsMode::Let.fermix_keyword(), "let");
    assert_eq!(MvsMode::Inout.fermix_keyword(), "inout");
    assert_eq!(MvsMode::Sink.fermix_keyword(), "sink");
}

#[test]
fn e2e_rust_resilient_move_witnesses_zero_copy() {
    let target = TargetAbi::host();
    let tmp = make_temp_dir("fermix_ffi_rust_e2e_move_witnesses");

    let account_def = StructDef {
        module: "bank::move_abi".to_string(),
        name: "Account".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![
            FieldDef::private("audit_magic", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
        ],
    };

    let stats_fn = FermixFunction::new(
        "bank::move_abi",
        "get_witness_stats",
        AbiVersion::V1_1,
        vec![],
        AbiType::Primitive(PrimitiveType::U64),
    );

    let spec = FermixModuleSpec {
        module: "bank::move_abi".to_string(),
        abi_version: AbiVersion::V1_1,
        structs: vec![account_def],
        enums: vec![],
        functions: vec![stats_fn.clone()],
    };

    let generated = generate_rust_bindings(
        &spec,
        &RustBindgenConfig {
            target,
            emit_vwt_runtime: true,
            emit_layout_assertions: true,
            module_doc: None,
        },
    )
    .expect("generate rust bindings");

    // Verify generated Rust FermixValueWitnessTable includes P2 move witness fields.
    assert!(generated.source.contains(
        "pub init_with_take: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>,"
    ));
    assert!(generated.source.contains(
        "pub assign_with_take: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>,"
    ));

    let vwt = &generated.value_witness_tables[0];
    let rust_abi_size = core::mem::size_of::<fermix_abi::FermixValueWitnessTable>();
    let rust_abi_align = core::mem::align_of::<fermix_abi::FermixValueWitnessTable>();
    let off_init_take = core::mem::offset_of!(fermix_abi::FermixValueWitnessTable, init_with_take);
    let off_assign_take =
        core::mem::offset_of!(fermix_abi::FermixValueWitnessTable, assign_with_take);

    let c_src = format!(
        r#"
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef struct AccountStorage {{
    uint64_t audit_magic;
    uint64_t id;
    int64_t balance;
}} AccountStorage;

typedef struct FermixValueWitnessTable {{
    uint32_t magic;
    uint16_t abi_major;
    uint16_t abi_minor;
    size_t size;
    size_t stride;
    size_t align;
    uint32_t flags;
    void (*init_default)(void*);
    void (*init_with_copy)(void*, const void*);
    void (*assign_with_copy)(void*, const void*);
    void (*destroy)(void*);
    void (*init_with_take)(void*, void*);
    void (*assign_with_take)(void*, void*);
}} FermixValueWitnessTable;

_Static_assert(sizeof(FermixValueWitnessTable) == {rust_abi_size}, "VWT size lockstep");
_Static_assert(_Alignof(FermixValueWitnessTable) == {rust_abi_align}, "VWT align lockstep");
_Static_assert(offsetof(FermixValueWitnessTable, init_with_take) == {off_init_take}, "init_with_take offset");
_Static_assert(offsetof(FermixValueWitnessTable, assign_with_take) == {off_assign_take}, "assign_with_take offset");

static uint64_t g_copy_calls = 0;
static uint64_t g_take_init_calls = 0;
static uint64_t g_take_assign_calls = 0;
static uint64_t g_destroy_calls = 0;

void {init_default}(void* dst) {{
    AccountStorage* a = (AccountStorage*)dst;
    a->audit_magic = 0xCAFEBABEULL;
    a->id = 0;
    a->balance = 0;
}}

void {init_with_copy}(void* dst, const void* src) {{
    g_copy_calls += 1;
    memcpy(dst, src, sizeof(AccountStorage));
}}

void {assign_with_copy}(void* dst, const void* src) {{
    g_copy_calls += 1;
    memcpy(dst, src, sizeof(AccountStorage));
}}

void {destroy}(void* ptr) {{
    AccountStorage* a = (AccountStorage*)ptr;
    a->audit_magic = 0;
    a->balance = 0;
    g_destroy_calls += 1;
}}

void {init_with_take}(void* dst, void* src) {{
    g_take_init_calls += 1;
    memcpy(dst, src, sizeof(AccountStorage));
    AccountStorage* s = (AccountStorage*)src;
    s->audit_magic = 0;
    s->balance = 0;
}}

void {assign_with_take}(void* dst, void* src) {{
    if (dst == src) {{
        return;
    }}
    g_take_assign_calls += 1;
    {destroy}(dst);
    memcpy(dst, src, sizeof(AccountStorage));
    AccountStorage* s = (AccountStorage*)src;
    s->audit_magic = 0;
    s->balance = 0;
}}

static const FermixValueWitnessTable ACCOUNT_VWT = {{
    .magic = 0x464D5831u,
    .abi_major = 1,
    .abi_minor = 1,
    .size = sizeof(AccountStorage),
    .stride = sizeof(AccountStorage),
    .align = _Alignof(AccountStorage),
    .flags = 0xDu,
    .init_default = {init_default},
    .init_with_copy = {init_with_copy},
    .assign_with_copy = {assign_with_copy},
    .destroy = {destroy},
    .init_with_take = {init_with_take},
    .assign_with_take = {assign_with_take},
}};

const FermixValueWitnessTable* {vwt_sym}(void) {{
    return &ACCOUNT_VWT;
}}

uint64_t {get_id}(const void* self_ptr) {{
    return ((const AccountStorage*)self_ptr)->id;
}}

void {set_id}(void* self_ptr, uint64_t val) {{
    ((AccountStorage*)self_ptr)->id = val;
}}

int64_t {get_balance}(const void* self_ptr) {{
    return ((const AccountStorage*)self_ptr)->balance;
}}

void {set_balance}(void* self_ptr, int64_t val) {{
    ((AccountStorage*)self_ptr)->balance = val;
}}

uint64_t {stats_sym}(void) {{
    /* Pack: copies(bits 48..63) | take_init(32..47) | take_assign(16..31) | destroys(0..15) */
    return (g_copy_calls << 48)
         | (g_take_init_calls << 32)
         | (g_take_assign_calls << 16)
         | g_destroy_calls;
}}
"#,
        init_default = vwt.init_default_symbol,
        init_with_copy = vwt.init_with_copy_symbol,
        assign_with_copy = vwt.assign_with_copy_symbol,
        destroy = vwt.destroy_symbol,
        init_with_take = vwt.init_with_take_symbol,
        assign_with_take = vwt.assign_with_take_symbol,
        vwt_sym = vwt.vwt_symbol,
        get_id = vwt.public_fields[0].getter_symbol,
        set_id = vwt.public_fields[0].setter_symbol,
        get_balance = vwt.public_fields[1].getter_symbol,
        set_balance = vwt.public_fields[1].setter_symbol,
        stats_sym = stats_fn.mangled_symbol(),
    );

    let c_path = tmp.join("move_abi.c");
    let so_path = tmp.join("libmove_abi.so");
    fs::write(&c_path, c_src).expect("write move_abi.c");

    let gcc_out = cc_command()
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .args([
            "-std=c23", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror", "-o",
        ])
        .arg(&so_path)
        .arg(&c_path)
        .output()
        .expect("invoke C23 compiler");
    assert!(
        gcc_out.status.success(),
        "C23 compiler failed:\n{}",
        String::from_utf8_lossy(&gcc_out.stderr)
    );

    fs::write(tmp.join("bindings.rs"), &generated.source).expect("write bindings.rs");

    let caller_rs = format!(
        r#"
mod bindings;

const _: () = {{
    assert!(core::mem::size_of::<bindings::FermixValueWitnessTable>() == {rust_abi_size});
    assert!(core::mem::align_of::<bindings::FermixValueWitnessTable>() == {rust_abi_align});
    assert!(core::mem::offset_of!(bindings::FermixValueWitnessTable, init_with_take) == {off_init_take});
    assert!(core::mem::offset_of!(bindings::FermixValueWitnessTable, assign_with_take) == {off_assign_take});
}};

#[forbid(unsafe_code)]
fn main() {{
    use bindings::{{Account, get_witness_stats}};

    let (moved_id, moved_bal, final_id, final_bal) = {{
        let mut a = Account::new();
        a.set_id(101);
        a.set_balance(5000);

        let mut b = Account::take_from(a);
        let mid = b.id();
        let mbal = b.balance();

        let mut c = Account::new();
        c.set_id(202);
        c.set_balance(9000);

        b.assign_from_take(c);
        (mid, mbal, b.id(), b.balance())
    }};

    let packed = get_witness_stats();
    let copies = (packed >> 48) & 0xFFFF;
    let take_init = (packed >> 32) & 0xFFFF;
    let take_assign = (packed >> 16) & 0xFFFF;
    let destroys = packed & 0xFFFF;
    println!(
        "moved=({{moved_id}},{{moved_bal}}) final=({{final_id}},{{final_bal}}) copies={{copies}} take_init={{take_init}} take_assign={{take_assign}} destroys={{destroys}}"
    );
}}
"#
    );

    let main_rs_path = tmp.join("main.rs");
    let bin_path = tmp.join("move_caller");
    fs::write(&main_rs_path, caller_rs).expect("write main.rs");

    let rustc_out = Command::new(rustc_bin())
        .args([
            "--edition",
            "2024",
            "-D",
            "warnings",
            "-L",
            &format!("native={}", tmp.display()),
            "-l",
            "dylib=move_abi",
            "-C",
            &format!("link-arg=-Wl,-rpath,{}", tmp.display()),
            "-o",
        ])
        .arg(&bin_path)
        .arg(&main_rs_path)
        .output()
        .expect("invoke rustc");
    assert!(
        rustc_out.status.success(),
        "rustc failed:\n{}",
        String::from_utf8_lossy(&rustc_out.stderr)
    );

    let run_out = Command::new(&bin_path)
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .output()
        .expect("run move_caller");
    assert!(
        run_out.status.success(),
        "move_caller failed:\n{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "moved=(101,5000) final=(202,9000) copies=0 take_init=1 take_assign=1 destroys=2"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn e2e_frozen_struct_pub_fields_forbid_unsafe_roundtrip() {
    let target = TargetAbi::host();
    let tmp = make_temp_dir("fermix_ffi_rust_e2e_frozen_pub_fields");

    // 1. Define a frozen struct whose AST/ABI fields default to `FieldDef::private`,
    //    verifying that `bindgen-rust` still emits `pub` on every frozen struct field.
    let frame_header_def = StructDef {
        module: "net::frame".to_string(),
        name: "FrameHeader".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::private("version", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::private("flags", AbiType::Primitive(PrimitiveType::U32)),
            FieldDef::private("payload_len", AbiType::Primitive(PrimitiveType::U32)),
        ],
    };
    let frame_header_layout =
        compute_frozen_layout(&frame_header_def, &target).expect("frame header layout");
    assert_eq!(frame_header_layout.size, 16);
    assert_eq!(frame_header_layout.align, 8);

    let update_fn = FermixFunction::new(
        "net::frame",
        "update_frame_header",
        AbiVersion::V1_0,
        vec![
            FermixParam::inout_param("hdr", AbiType::FrozenStruct(frame_header_layout.clone())),
            FermixParam::sink_param("extra_payload", AbiType::Primitive(PrimitiveType::U32)),
        ],
        AbiType::FrozenStruct(frame_header_layout.clone()),
    );
    let checksum_fn = FermixFunction::new(
        "net::frame",
        "checksum_frame_header",
        AbiVersion::V1_0,
        vec![FermixParam::let_param(
            "hdr",
            AbiType::FrozenStruct(frame_header_layout),
        )],
        AbiType::Primitive(PrimitiveType::I64),
    );

    let spec = FermixModuleSpec {
        module: "net::frame".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![frame_header_def],
        enums: vec![],
        functions: vec![update_fn.clone(), checksum_fn.clone()],
    };

    let generated = generate_rust_bindings(
        &spec,
        &RustBindgenConfig {
            target,
            emit_vwt_runtime: false,
            emit_layout_assertions: true,
            module_doc: None,
        },
    )
    .expect("generate rust bindings for FrameHeader");

    // Verify frozen struct fields are `pub` with repr(C), derives, and layout assertions intact.
    assert!(generated.source.contains("#[repr(C)]"));
    assert!(
        generated
            .source
            .contains("#[derive(Debug, Clone, Copy, PartialEq)]")
    );
    assert!(generated.source.contains("    pub version: i64,"));
    assert!(generated.source.contains("    pub flags: u32,"));
    assert!(generated.source.contains("    pub payload_len: u32,"));
    assert!(
        generated
            .source
            .contains("assert!(core::mem::size_of::<FrameHeader>() == 16);")
    );
    assert!(
        generated
            .source
            .contains("assert!(core::mem::align_of::<FrameHeader>() == 8);")
    );
    assert!(
        generated
            .source
            .contains("assert!(core::mem::offset_of!(FrameHeader, version) == 0);")
    );
    assert!(
        generated
            .source
            .contains("assert!(core::mem::offset_of!(FrameHeader, flags) == 8);")
    );
    assert!(
        generated
            .source
            .contains("assert!(core::mem::offset_of!(FrameHeader, payload_len) == 12);")
    );

    // Verify resilient struct opaque handles keep their internal storage fields private.
    let resilient_spec = FermixModuleSpec {
        module: "net::frame".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![StructDef {
            module: "net::frame".to_string(),
            name: "OpaqueSession".to_string(),
            resilience: StructResilience::Resilient,
            fields: vec![
                FieldDef::private("secret", AbiType::Primitive(PrimitiveType::U64)),
                FieldDef::public("session_id", AbiType::Primitive(PrimitiveType::U64)),
            ],
        }],
        enums: vec![],
        functions: vec![],
    };
    let resilient_gen = generate_rust_bindings(
        &resilient_spec,
        &RustBindgenConfig {
            target,
            emit_vwt_runtime: true,
            emit_layout_assertions: true,
            module_doc: None,
        },
    )
    .expect("generate rust bindings for resilient struct");
    assert!(resilient_gen.source.contains("pub struct OpaqueSession {"));
    assert!(
        resilient_gen
            .source
            .contains("    ptr: core::ptr::NonNull<core::ffi::c_void>,")
    );
    assert!(
        resilient_gen
            .source
            .contains("    vwt: *const FermixValueWitnessTable,")
    );
    assert!(
        resilient_gen
            .source
            .contains("    layout: std::alloc::Layout,")
    );
    assert!(!resilient_gen.source.contains("pub ptr:"));
    assert!(!resilient_gen.source.contains("pub vwt:"));
    assert!(!resilient_gen.source.contains("pub layout:"));

    // 2. Compile a real C23 shared library operating on FrameHeader.
    let c_src = format!(
        r#"
#include <stddef.h>
#include <stdint.h>

typedef struct FrameHeader {{
    int64_t version;
    uint32_t flags;
    uint32_t payload_len;
}} FrameHeader;

_Static_assert(sizeof(FrameHeader) == 16, "FrameHeader size");
_Static_assert(_Alignof(FrameHeader) == 8, "FrameHeader align");
_Static_assert(offsetof(FrameHeader, version) == 0, "FrameHeader.version offset");
_Static_assert(offsetof(FrameHeader, flags) == 8, "FrameHeader.flags offset");
_Static_assert(offsetof(FrameHeader, payload_len) == 12, "FrameHeader.payload_len offset");

FrameHeader {update_sym}(FrameHeader* hdr, uint32_t extra_payload) {{
    hdr->version += 1;
    hdr->flags |= 0x10u;
    hdr->payload_len += extra_payload;
    return *hdr;
}}

int64_t {checksum_sym}(const FrameHeader* hdr) {{
    return hdr->version * 1000 + (int64_t)hdr->flags * 100 + (int64_t)hdr->payload_len;
}}
"#,
        update_sym = update_fn.mangled_symbol(),
        checksum_sym = checksum_fn.mangled_symbol(),
    );

    let c_path = tmp.join("frame_proto.c");
    let so_path = tmp.join("libframe_proto.so");
    fs::write(&c_path, c_src).expect("write frame_proto.c");

    let gcc_out = cc_command()
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .args([
            "-std=c23", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror", "-o",
        ])
        .arg(&so_path)
        .arg(&c_path)
        .output()
        .expect("invoke C23 compiler");
    assert!(
        gcc_out.status.success(),
        "C23 compiler failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&gcc_out.stdout),
        String::from_utf8_lossy(&gcc_out.stderr)
    );

    // 3. Write generated bindings into `mod bindings;` and call from a `#![forbid(unsafe_code)]`
    //    caller module constructing and mutating frozen struct fields directly.
    fs::write(tmp.join("bindings.rs"), &generated.source).expect("write bindings.rs");

    let caller_rs = r#"
mod bindings;

mod caller {
    #![forbid(unsafe_code)]

    use crate::bindings;

    pub fn run() {
        assert_eq!(core::mem::size_of::<bindings::FrameHeader>(), 16);
        assert_eq!(core::mem::align_of::<bindings::FrameHeader>(), 8);
        assert_eq!(core::mem::offset_of!(bindings::FrameHeader, version), 0);
        assert_eq!(core::mem::offset_of!(bindings::FrameHeader, flags), 8);
        assert_eq!(core::mem::offset_of!(bindings::FrameHeader, payload_len), 12);

        let mut hdr = bindings::FrameHeader {
            version: 2,
            flags: 7,
            payload_len: 128,
        };
        hdr.flags = 9;

        let returned = bindings::update_frame_header(&mut hdr, 64);
        assert_eq!(hdr, returned);

        let checksum = bindings::checksum_frame_header(&hdr);
        println!(
            "version={} flags={} payload_len={} checksum={}",
            hdr.version, hdr.flags, hdr.payload_len, checksum
        );
    }
}

fn main() {
    caller::run();
}
"#;
    let main_rs_path = tmp.join("main.rs");
    let bin_path = tmp.join("frame_caller");
    fs::write(&main_rs_path, caller_rs).expect("write main.rs");

    let rustc_out = Command::new(rustc_bin())
        .args([
            "--edition",
            "2024",
            "-D",
            "warnings",
            "-L",
            &format!("native={}", tmp.display()),
            "-l",
            "dylib=frame_proto",
            "-C",
            &format!("link-arg=-Wl,-rpath,{}", tmp.display()),
            "-o",
        ])
        .arg(&bin_path)
        .arg(&main_rs_path)
        .output()
        .expect("invoke rustc");
    assert!(
        rustc_out.status.success(),
        "rustc failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rustc_out.stdout),
        String::from_utf8_lossy(&rustc_out.stderr)
    );

    // 4. Execute the Rust binary and verify exact round-trip field values.
    let run_out = Command::new(&bin_path)
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .output()
        .expect("run frame_caller");
    assert!(
        run_out.status.success(),
        "frame_caller failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );

    let stdout = String::from_utf8_lossy(&run_out.stdout).trim().to_string();
    assert_eq!(stdout, "version=3 flags=25 payload_len=192 checksum=5692");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn e2e_enum_and_result_into_result_forbid_unsafe() {
    let target = TargetAbi::host();
    let tmp = make_temp_dir("fermix_ffi_rust_enum_result");

    let method_def = EnumDef {
        module: "http_proto".to_string(),
        name: "HttpMethod".to_string(),
        variants: vec![
            EnumVariantDef::unit("Get", 0),
            EnumVariantDef::unit("Post", 1),
            EnumVariantDef::unit("Put", 2),
        ],
    };
    let err_def = EnumDef {
        module: "http_proto".to_string(),
        name: "HttpErr".to_string(),
        variants: vec![
            EnumVariantDef::unit("InvalidMethod", 0),
            EnumVariantDef::tuple("BadHeader", 1, vec![AbiType::Primitive(PrimitiveType::I64)]),
            EnumVariantDef::struct_variant(
                "TooLarge",
                2,
                vec![
                    FieldDef::public("size", AbiType::Primitive(PrimitiveType::U64)),
                    FieldDef::public("limit", AbiType::Primitive(PrimitiveType::U64)),
                ],
            ),
        ],
    };
    let method_layout = compute_enum_layout(&method_def, &target).expect("method layout");
    let err_layout = compute_enum_layout(&err_def, &target).expect("err layout");

    let parse_fn = FermixFunction {
        module: "http_proto".to_string(),
        name: "parse_method".to_string(),
        abi_version: AbiVersion::V1_0,
        pin_minor_version: false,
        params: vec![FermixParam::sink_param(
            "code",
            AbiType::Primitive(PrimitiveType::I32),
        )],
        return_ty: AbiType::Result {
            ok: Box::new(AbiType::Enum(method_layout)),
            err: Box::new(AbiType::Enum(err_layout.clone())),
        },
        link_symbol_override: Some("parse_method".to_string()),
        doc: None,
    };
    let inspect_err_fn = FermixFunction {
        module: "http_proto".to_string(),
        name: "err_score".to_string(),
        abi_version: AbiVersion::V1_0,
        pin_minor_version: false,
        params: vec![FermixParam::sink_param("e", AbiType::Enum(err_layout))],
        return_ty: AbiType::Primitive(PrimitiveType::I64),
        link_symbol_override: Some("err_score".to_string()),
        doc: None,
    };

    let spec = FermixModuleSpec {
        module: "http_proto".to_string(),
        abi_version: AbiVersion::V1_0,
        structs: vec![],
        enums: vec![method_def, err_def],
        functions: vec![parse_fn, inspect_err_fn],
    };

    let generated =
        generate_rust_bindings(&spec, &RustBindgenConfig::default()).expect("generate bindings");
    fs::write(tmp.join("bindings.rs"), &generated.source).expect("write bindings.rs");

    // Compile a C23 shared library matching c23.rs's exact enum + Result ABI layout.
    let c_src = r#"
#include <stdint.h>

typedef struct fermix_enum_HttpMethod {
    uint32_t tag;
    union {
        uint8_t _fermix_unit;
    } payload;
} fermix_enum_HttpMethod;

typedef struct fermix_enum_HttpErr {
    uint32_t tag;
    union {
        uint8_t _fermix_unit;
        struct { int64_t f0; } v_BadHeader;
        struct { uint64_t size; uint64_t limit; } v_TooLarge;
    } payload;
} fermix_enum_HttpErr;

typedef struct fermix_res_method_err {
    uint8_t tag;
    union {
        fermix_enum_HttpMethod ok;
        fermix_enum_HttpErr err;
    } payload;
} fermix_res_method_err;

fermix_res_method_err parse_method(int32_t code) {
    fermix_res_method_err res = {0};
    if (code == 0) {
        res.tag = 0;
        res.payload.ok = (fermix_enum_HttpMethod){ .tag = 1u, .payload = { ._fermix_unit = 0u } };
    } else if (code == 1) {
        res.tag = 1;
        res.payload.err = (fermix_enum_HttpErr){ .tag = 0u, .payload = { ._fermix_unit = 0u } };
    } else if (code == 2) {
        res.tag = 1;
        res.payload.err = (fermix_enum_HttpErr){ .tag = 1u, .payload = { .v_BadHeader = { .f0 = 77 } } };
    } else {
        res.tag = 1;
        res.payload.err = (fermix_enum_HttpErr){ .tag = 2u, .payload = { .v_TooLarge = { .size = 2048, .limit = 1024 } } };
    }
    return res;
}

int64_t err_score(fermix_enum_HttpErr e) {
    if (e.tag == 0u) return 1;
    if (e.tag == 1u) return e.payload.v_BadHeader.f0;
    if (e.tag == 2u) return (int64_t)(e.payload.v_TooLarge.size - e.payload.v_TooLarge.limit);
    return -1;
}
"#;
    let c_path = tmp.join("http_proto.c");
    let so_path = tmp.join("libhttp_proto.so");
    fs::write(&c_path, c_src).expect("write http_proto.c");

    let cc_out = cc_command()
        .args([
            "-std=c23", "-shared", "-fPIC", "-Wall", "-Wextra", "-Werror", "-o",
        ])
        .arg(&so_path)
        .arg(&c_path)
        .output()
        .expect("compile libhttp_proto.so");
    assert!(
        cc_out.status.success(),
        "gcc failed:
{}",
        String::from_utf8_lossy(&cc_out.stderr)
    );

    let caller_rs = r#"
mod bindings;

mod caller {
    #![forbid(unsafe_code)]

    use crate::bindings::{self, HttpErr, HttpMethod, RawHttpErr};

    pub fn run() {
        let raw_ok = bindings::parse_method(0).into_result().unwrap();
        assert_eq!(raw_ok.into_enum(), HttpMethod::Post);

        let raw_e1 = bindings::parse_method(1).into_result().unwrap_err();
        assert_eq!(raw_e1.into_enum(), HttpErr::InvalidMethod);
        assert_eq!(format!("{raw_e1:?}"), "InvalidMethod");

        let e2 = bindings::parse_method(2)
            .into_result()
            .map(|m| m.into_enum())
            .map_err(HttpErr::from);
        assert_eq!(e2, Err(HttpErr::BadHeader(77)));

        let e3 = bindings::parse_method(3)
            .into_result()
            .map(|m| m.into_enum())
            .map_err(HttpErr::from);
        assert_eq!(
            e3,
            Err(HttpErr::TooLarge {
                size: 2048,
                limit: 1024
            })
        );

        let score = bindings::err_score(RawHttpErr::from_enum(HttpErr::TooLarge {
            size: 5000,
            limit: 1000,
        }));
        assert_eq!(score, 4000);
        println!("enum_ok");
    }
}

fn main() {
    caller::run();
}
"#;
    let main_rs_path = tmp.join("main.rs");
    let bin_path = tmp.join("enum_caller");
    fs::write(&main_rs_path, caller_rs).expect("write main.rs");

    let rustc_out = Command::new(rustc_bin())
        .args([
            "--edition",
            "2024",
            "-D",
            "warnings",
            "-L",
            &format!("native={}", tmp.display()),
            "-l",
            "dylib=http_proto",
            "-C",
            &format!("link-arg=-Wl,-rpath,{}", tmp.display()),
            "-o",
        ])
        .arg(&bin_path)
        .arg(&main_rs_path)
        .output()
        .expect("invoke rustc");
    assert!(
        rustc_out.status.success(),
        "rustc failed:
stdout: {}
stderr: {}",
        String::from_utf8_lossy(&rustc_out.stdout),
        String::from_utf8_lossy(&rustc_out.stderr)
    );

    let run_out = Command::new(&bin_path)
        .env("LD_LIBRARY_PATH", ld_library_path_with(&tmp))
        .output()
        .expect("run enum_caller");
    assert!(
        run_out.status.success(),
        "enum_caller failed:
{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "enum_ok");

    let _ = fs::remove_dir_all(&tmp);
}
