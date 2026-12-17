//! End-to-end C23 / C++23 bidirectional FFI integration tests for `fermix-ffi-c`.

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fermix_abi::{
    AbiType, AbiVersion, EnumDef, EnumVariantDef, FieldDef, PrimitiveType, StructDef,
    StructResilience, TargetAbi, compute_enum_layout, compute_frozen_layout,
};
use fermix_ffi_c::{
    CConstValue, CHeaderConfig, CType, DiagnosticSeverity, ExportedFn, ExportedParam,
    export_c_header, export_c_header_with_enums, import_c_header, parse_c_header,
};

fn gcc_path() -> String {
    std::env::var("CC").unwrap_or_else(|_| "gcc".to_string())
}

fn gxx_path() -> String {
    std::env::var("CXX").unwrap_or_else(|_| "g++".to_string())
}

fn compiler_cmd(program: impl AsRef<str>) -> Command {
    let parts: Vec<&str> = program.as_ref().split_whitespace().collect();
    if let Some((first, rest)) = parts.split_first() {
        let mut cmd = Command::new(first);
        cmd.args(rest);
        cmd
    } else {
        Command::new("gcc")
    }
}

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fermix-ffi-c-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("failed to create temp test dir");
    dir
}

/// Test 1: Parse a real C header with structs, constants, enums, and functions ->
/// verify generated Fermix `frozen struct` + `extern "C" fn` output and layout alignment.
#[test]
fn test_1_c_header_import_to_fermix_and_layout_alignment() {
    let header = r#"
/* Geometry C23 Header */
#pragma once
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

#define GEOM_API_VERSION 2
#define GEOM_PI 3.141592653589793
#define GEOM_MAX_POINTS (1024U) // trailing comment

typedef enum GeomStatus {
    GEOM_OK = 0,
    GEOM_ERR_INVALID = -1,
    GEOM_ERR_OVERFLOW = 1 << 2,
} GeomStatus;

typedef struct Vec3 {
    uint8_t tag;
    double x;
    double y;
    double z;
    bool normalized;
} Vec3;

struct Transform {
    Vec3 origin;
    float scale;
    uint32_t flags;
};

typedef uint64_t EntityId;

extern double vec3_dot(const Vec3 *a, const Vec3 *b);
void vec3_scale(Vec3 *v, double factor);
extern GeomStatus transform_apply(const struct Transform *tx, Vec3 *out_pt, size_t count);
bool entity_is_valid(EntityId id);
"#;

    let result = import_c_header("geometry", header);
    let m = &result.module;

    assert!(
        m.diagnostics.is_empty(),
        "expected zero diagnostics on clean C header, got: {:?}",
        m.diagnostics
    );

    // Verify parsed constants
    assert_eq!(m.constants.len(), 3);
    assert_eq!(m.constants[0].name, "GEOM_API_VERSION");
    assert_eq!(m.constants[0].value, CConstValue::Int(2));
    assert_eq!(m.constants[1].name, "GEOM_PI");
    assert!(
        matches!(m.constants[1].value, CConstValue::Float(v) if (v - std::f64::consts::PI).abs() < 1e-12)
    );
    assert_eq!(m.constants[2].name, "GEOM_MAX_POINTS");
    assert_eq!(m.constants[2].value, CConstValue::Int(1024));

    // Verify parsed enum
    assert_eq!(m.enums.len(), 1);
    assert_eq!(m.enums[0].effective_name(), "GeomStatus");
    assert_eq!(m.enums[0].variants[1].value, Some(-1));
    assert_eq!(m.enums[0].variants[2].value, Some(4));

    // Verify parsed structs and exact ABI layout alignment on host target
    assert_eq!(m.structs.len(), 2);
    let target = TargetAbi::host();
    let layouts = m
        .compute_struct_layouts(&target)
        .expect("failed to compute ABI layouts for imported C structs");

    let vec3 = &layouts["Vec3"];
    // tag(0,1) + 7 pad + x(8,8) + y(16,8) + z(24,8) + normalized(32,1) + 7 tail pad = 40 bytes, align 8
    assert_eq!(vec3.size, 40);
    assert_eq!(vec3.align, 8);
    assert_eq!(vec3.field_offset("tag"), Some(0));
    assert_eq!(vec3.field_offset("x"), Some(8));
    assert_eq!(vec3.field_offset("y"), Some(16));
    assert_eq!(vec3.field_offset("z"), Some(24));
    assert_eq!(vec3.field_offset("normalized"), Some(32));

    let tx = &layouts["Transform"];
    // origin(0,40) + scale(40,4) + flags(44,4) = 48 bytes, align 8
    assert_eq!(tx.size, 48);
    assert_eq!(tx.align, 8);
    assert_eq!(tx.field_offset("origin"), Some(0));
    assert_eq!(tx.field_offset("scale"), Some(40));
    assert_eq!(tx.field_offset("flags"), Some(44));

    // Verify generated Fermix source syntax
    let fermix = &result.fermix_source;
    assert!(fermix.contains("pub const GEOM_API_VERSION: i64 = 2;"));
    assert!(fermix.contains("pub const GEOM_PI: f64 = 3.141592653589793;"));
    assert!(fermix.contains("pub frozen struct Vec3 {"));
    assert!(fermix.contains("    pub tag: u8,"));
    assert!(fermix.contains("    pub x: f64,"));
    assert!(fermix.contains("    pub normalized: bool,"));
    assert!(fermix.contains("pub frozen struct Transform {"));
    assert!(fermix.contains("pub type EntityId = u64;"));
    assert!(
        fermix.contains("pub extern \"C\" fn vec3_dot(let a: *Vec3, let b: *Vec3) -> f64;"),
        "unexpected fermix:\n{fermix}"
    );
    assert!(
        fermix.contains("pub extern \"C\" fn vec3_scale(inout v: Vec3, factor: f64) -> unit;"),
        "unexpected fermix:\n{fermix}"
    );
    assert!(
        fermix.contains("pub extern \"C\" fn transform_apply(let tx: *Transform, inout out_pt: Vec3, count: usize) -> GeomStatus;"),
        "unexpected fermix:\n{fermix}"
    );
    assert!(fermix.contains("pub extern \"C\" fn entity_is_valid(id: EntityId) -> bool;"));
}

/// Test 2: Generate a C23 `.h` header from `fermix-abi` `frozen` + `resilient` definitions ->
/// compile a real C23 client (`-std=c23 -Wall -Wextra -Wpedantic -Werror`) AND a real C++23
/// client (`-std=c++23 -Wall -Wextra -Werror`) against a compiled C library implementing
/// those symbols, execute both binaries, and assert exact runtime outputs.
#[test]
fn test_2_export_c23_header_compile_and_run_c23_and_cpp23_clients() {
    let target = TargetAbi::host();
    let config = CHeaderConfig::new("bank", target).with_abi_version(AbiVersion::V1_0);

    // 1. Frozen struct: `Money` (padded layout: u8 currency + i64 cents + bool settled)
    let money_def = StructDef {
        module: "bank".to_string(),
        name: "Money".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("currency_code", AbiType::Primitive(PrimitiveType::U8)),
            FieldDef::public("cents", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::public("settled", AbiType::Primitive(PrimitiveType::Bool)),
        ],
    };
    let money_layout = compute_frozen_layout(&money_def, &target).expect("money frozen layout");

    // 2. Resilient struct: `Account` (public `id: u64`, public `balance: i64`, private `internal_salt: u32`)
    let account_def = StructDef {
        module: "bank".to_string(),
        name: "Account".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![
            FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::private("internal_salt", AbiType::Primitive(PrimitiveType::U32)),
        ],
    };

    // 3. Exported functions (both mangled and extern "C")
    let fns = vec![
        ExportedFn::mangled(
            "bank",
            "money_add",
            vec![
                ExportedParam::by_value("lhs", AbiType::FrozenStruct(money_layout.clone())),
                ExportedParam::by_value("rhs", AbiType::FrozenStruct(money_layout.clone())),
            ],
            AbiType::FrozenStruct(money_layout.clone()),
        )
        .with_doc("Adds two frozen Money values."),
        ExportedFn::mangled(
            "bank",
            "account_deposit",
            vec![
                ExportedParam::mut_ptr(
                    "acct",
                    AbiType::ResilientRef {
                        module: "bank".to_string(),
                        name: "Account".to_string(),
                    },
                ),
                ExportedParam::const_ptr("amount", AbiType::FrozenStruct(money_layout)),
            ],
            AbiType::Primitive(PrimitiveType::I64),
        )
        .with_doc("Deposits Money into a resilient Account and returns new balance."),
    ];

    let exported = export_c_header(&config, &[money_def, account_def], &fns)
        .expect("export_c_header should succeed");

    // Verify header structure
    assert!(exported.header_source.contains("#pragma once"));
    assert!(exported.header_source.contains("#ifdef __cplusplus"));
    assert!(
        exported
            .header_source
            .contains("_Static_assert(sizeof(Money) == 24")
    );
    assert!(
        exported
            .header_source
            .contains("_Static_assert(offsetof(Money, cents) == 8")
    );
    assert!(
        exported
            .header_source
            .contains("typedef struct Account Account;")
    );
    assert!(exported.header_source.contains("typedef struct fermix_vwt"));

    let vwt = &exported.value_witness_tables[0];
    let sym_vwt = &vwt.vwt_symbol;
    let sym_init = &vwt.init_default_symbol;
    let sym_copy = &vwt.init_with_copy_symbol;
    let sym_assign = &vwt.assign_with_copy_symbol;
    let sym_destroy = &vwt.destroy_symbol;
    let sym_init_take = &vwt.init_with_take_symbol;
    let sym_assign_take = &vwt.assign_with_take_symbol;
    let sym_get_id = &vwt.public_fields[0].getter_symbol;
    let sym_set_id = &vwt.public_fields[0].setter_symbol;
    let sym_get_bal = &vwt.public_fields[1].getter_symbol;
    let sym_set_bal = &vwt.public_fields[1].setter_symbol;
    let sym_money_add = &exported.exported_symbols[0].1;
    let sym_deposit = &exported.exported_symbols[1].1;

    let dir = make_temp_dir("test2");
    let header_path = dir.join("bank.h");
    fs::write(&header_path, &exported.header_source).expect("write bank.h");

    // Implement the C library providing the concrete symbols declared in `bank.h`.
    let lib_c = format!(
        r#"
#include "bank.h"
#include <string.h>

struct Account {{
    uint64_t id;
    int64_t balance;
    uint32_t internal_salt;
}};

void {sym_init}(Account* dst) {{
    dst->id = 0;
    dst->balance = 0;
    dst->internal_salt = 0xCAFEBABEU;
}}

void {sym_copy}(Account* dst, const Account* src) {{
    *dst = *src;
}}

void {sym_assign}(Account* dst, const Account* src) {{
    *dst = *src;
}}

void {sym_destroy}(Account* ptr) {{
    ptr->internal_salt = 0;
}}

void {sym_init_take}(Account* dst, Account* src) {{
    *dst = *src;
    src->internal_salt = 0;
}}

void {sym_assign_take}(Account* dst, Account* src) {{
    if (dst == src) {{
        return;
    }}
    {sym_destroy}(dst);
    *dst = *src;
    src->internal_salt = 0;
}}

static void vwt_init_trampoline(void* dst) {{ {sym_init}((Account*)dst); }}
static void vwt_copy_trampoline(void* dst, const void* src) {{ {sym_copy}((Account*)dst, (const Account*)src); }}
static void vwt_assign_trampoline(void* dst, const void* src) {{ {sym_assign}((Account*)dst, (const Account*)src); }}
static void vwt_destroy_trampoline(void* ptr) {{ {sym_destroy}((Account*)ptr); }}
static void vwt_init_take_trampoline(void* dst, void* src) {{ {sym_init_take}((Account*)dst, (Account*)src); }}
static void vwt_assign_take_trampoline(void* dst, void* src) {{ {sym_assign_take}((Account*)dst, (Account*)src); }}

static const FermixValueWitnessTable ACCOUNT_VWT = {{
    .magic = FERMIX_VWT_MAGIC,
    .abi_major = 1,
    .abi_minor = 1,
    .size = sizeof(struct Account),
    .stride = sizeof(struct Account),
    .align = alignof(struct Account),
    .flags = 11U,
    .init_default = vwt_init_trampoline,
    .init_with_copy = vwt_copy_trampoline,
    .assign_with_copy = vwt_assign_trampoline,
    .destroy = vwt_destroy_trampoline,
    .init_with_take = vwt_init_take_trampoline,
    .assign_with_take = vwt_assign_take_trampoline,
}};

const fermix_vwt_t* {sym_vwt}(void) {{
    return &ACCOUNT_VWT;
}}

uint64_t {sym_get_id}(const Account* self) {{ return self->id; }}
void {sym_set_id}(Account* self, uint64_t value) {{ self->id = value; }}
int64_t {sym_get_bal}(const Account* self) {{ return self->balance; }}
void {sym_set_bal}(Account* self, int64_t value) {{ self->balance = value; }}

Money {sym_money_add}(Money lhs, Money rhs) {{
    Money out = {{
        .currency_code = lhs.currency_code,
        .cents = lhs.cents + rhs.cents,
        .settled = lhs.settled && rhs.settled,
    }};
    return out;
}}

int64_t {sym_deposit}(Account* acct, const Money* amount) {{
    acct->balance += amount->cents;
    return acct->balance;
}}
"#
    );
    let lib_c_path = dir.join("bank_impl.c");
    let lib_obj_path = dir.join("bank_impl.o");
    fs::write(&lib_c_path, &lib_c).expect("write bank_impl.c");

    // Compile the C library object with strict C23 flags.
    let lib_out = compiler_cmd(gcc_path())
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Wpedantic",
            "-Werror",
            "-c",
        ])
        .arg(&lib_c_path)
        .arg("-o")
        .arg(&lib_obj_path)
        .output()
        .expect("run gcc on bank_impl.c");
    assert!(
        lib_out.status.success(),
        "bank_impl.c failed to compile under strict C23:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&lib_out.stdout),
        String::from_utf8_lossy(&lib_out.stderr)
    );

    // Write & compile strict C23 client.
    let c23_client = format!(
        r#"
#include "bank.h"
#include <stdio.h>
#include <stdlib.h>

int main(void) {{
    Money a = {{ .currency_code = 1, .cents = 1500, .settled = true }};
    Money b = {{ .currency_code = 1, .cents = 2750, .settled = true }};
    Money total = {sym_money_add}(a, b);

    const fermix_vwt_t* vwt = {sym_vwt}();
    if (vwt->magic != FERMIX_VWT_MAGIC) {{
        return 10;
    }}

    Account* acct = (Account*)aligned_alloc(vwt->align, vwt->size);
    if (!acct) {{
        return 11;
    }}
    vwt->init_default(acct);
    {sym_set_id}(acct, 42U);
    {sym_set_bal}(acct, 10000);
    int64_t after = {sym_deposit}(acct, &total);

    printf("C23:id=%llu,total=%lld,balance=%lld,vwt_size=%zu\n",
           (unsigned long long){sym_get_id}(acct),
           (long long)total.cents,
           (long long)after,
           vwt->size);

    vwt->destroy(acct);
    free(acct);
    return 0;
}}
"#
    );
    let c23_path = dir.join("client_c23.c");
    let c23_bin = dir.join("client_c23");
    fs::write(&c23_path, &c23_client).expect("write client_c23.c");

    let c23_compile = compiler_cmd(gcc_path())
        .args(["-std=c23", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        .arg(&c23_path)
        .arg(&lib_obj_path)
        .arg("-o")
        .arg(&c23_bin)
        .output()
        .expect("compile C23 client");
    assert!(
        c23_compile.status.success(),
        "C23 client failed to compile:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&c23_compile.stdout),
        String::from_utf8_lossy(&c23_compile.stderr)
    );

    let c23_run = Command::new(&c23_bin).output().expect("execute C23 client");
    assert!(c23_run.status.success(), "C23 client exited non-zero");
    let c23_stdout = String::from_utf8_lossy(&c23_run.stdout);
    assert_eq!(
        c23_stdout.trim(),
        format!("C23:id=42,total=4250,balance=14250,vwt_size={}", vwt.size)
    );

    // Write & compile strict C++23 client against the exact same generated `bank.h`!
    let cpp23_client = format!(
        r#"
#include "bank.h"
#include <cstdlib>
#include <iostream>

int main() {{
    Money a{{1, 500, true}};
    Money b{{1, 750, true}};
    Money total = {sym_money_add}(a, b);

    const fermix_vwt_t* vwt = {sym_vwt}();
    if (vwt->magic != FERMIX_VWT_MAGIC) {{
        return 20;
    }}

    auto* acct = static_cast<Account*>(std::aligned_alloc(vwt->align, vwt->size));
    if (!acct) {{
        return 21;
    }}
    vwt->init_default(acct);
    {sym_set_id}(acct, 99U);
    {sym_set_bal}(acct, 5000);
    int64_t after = {sym_deposit}(acct, &total);

    std::cout << "CPP23:id=" << {sym_get_id}(acct)
              << ",total=" << total.cents
              << ",balance=" << after
              << ",vwt_size=" << vwt->size << "\n";

    vwt->destroy(acct);
    std::free(acct);
    return 0;
}}
"#
    );
    let cpp23_path = dir.join("client_cpp23.cpp");
    let cpp23_bin = dir.join("client_cpp23");
    fs::write(&cpp23_path, &cpp23_client).expect("write client_cpp23.cpp");

    let cpp23_compile = compiler_cmd(gxx_path())
        .args(["-std=c++23", "-Wall", "-Wextra", "-Werror"])
        .arg(&cpp23_path)
        .arg(&lib_obj_path)
        .arg("-o")
        .arg(&cpp23_bin)
        .output()
        .expect("compile C++23 client");
    assert!(
        cpp23_compile.status.success(),
        "C++23 client failed to compile:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&cpp23_compile.stdout),
        String::from_utf8_lossy(&cpp23_compile.stderr)
    );

    let cpp23_run = compiler_cmd(cpp23_bin.to_str().unwrap())
        .output()
        .expect("execute C++23 client");
    assert!(
        cpp23_run.status.success(),
        "C++23 client exited non-zero: {}",
        String::from_utf8_lossy(&cpp23_run.stderr)
    );
    let cpp23_stdout = String::from_utf8_lossy(&cpp23_run.stdout);
    assert_eq!(
        cpp23_stdout.trim(),
        format!("CPP23:id=99,total=1250,balance=6250,vwt_size={}", vwt.size)
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Test 3: Real system library header snippet (`hypot`/`fma` from `<math.h>` style
/// declarations) imported to Fermix declarations and verified against real `libm` linking.
#[test]
fn test_3_real_libm_header_import_and_link_verification() {
    // Realistic GNU/POSIX `<math.h>` declaration snippet with `extern`, `__THROW`, unnamed & named params.
    let math_header = r#"
#ifdef __cplusplus
extern "C" {
#endif

extern double hypot(double __x, double __y) __THROW;
extern double fma(double __x, double __y, double __z) __THROW;
extern float hypotf(float, float);

#ifdef __cplusplus
}
#endif
"#;

    let imported = import_c_header("libm", math_header);
    assert!(
        imported.module.diagnostics.is_empty(),
        "unexpected diagnostics for <math.h> snippet: {:?}",
        imported.module.diagnostics
    );
    assert_eq!(imported.module.functions.len(), 3);

    // Verify exact Fermix declarations emitted.
    assert!(
        imported
            .fermix_source
            .contains("pub extern \"C\" fn hypot(__x: f64, __y: f64) -> f64;"),
        "unexpected fermix:\n{}",
        imported.fermix_source
    );
    assert!(
        imported
            .fermix_source
            .contains("pub extern \"C\" fn fma(__x: f64, __y: f64, __z: f64) -> f64;"),
        "unexpected fermix:\n{}",
        imported.fermix_source
    );
    assert!(
        imported
            .fermix_source
            .contains("pub extern \"C\" fn hypotf(arg0: f32, arg1: f32) -> f32;"),
        "unexpected fermix:\n{}",
        imported.fermix_source
    );

    // Re-export the imported `hypot` and `fma` signatures into a C23 header and verify
    // they link directly against the system `-lm` (`libm`) with exact numerical outputs!
    let target = TargetAbi::host();
    let config = CHeaderConfig::new("libm_bridge", target);
    let libm_fns = vec![
        ExportedFn::extern_c(
            "libm",
            "hypot",
            vec![
                ExportedParam::by_value("x", AbiType::Primitive(PrimitiveType::F64)),
                ExportedParam::by_value("y", AbiType::Primitive(PrimitiveType::F64)),
            ],
            AbiType::Primitive(PrimitiveType::F64),
        ),
        ExportedFn::extern_c(
            "libm",
            "fma",
            vec![
                ExportedParam::by_value("x", AbiType::Primitive(PrimitiveType::F64)),
                ExportedParam::by_value("y", AbiType::Primitive(PrimitiveType::F64)),
                ExportedParam::by_value("z", AbiType::Primitive(PrimitiveType::F64)),
            ],
            AbiType::Primitive(PrimitiveType::F64),
        ),
    ];

    let exported = export_c_header(&config, &[], &libm_fns).expect("export libm bridge header");
    let dir = make_temp_dir("test3");
    let bridge_h = dir.join("libm_bridge.h");
    fs::write(&bridge_h, &exported.header_source).expect("write libm_bridge.h");

    // Deliberately do NOT include `<math.h>`: rely solely on our generated `libm_bridge.h`
    // declarations and link against `-lm`!
    let main_c = r#"
#include "libm_bridge.h"
#include <stdio.h>

int main(void) {
    double h = hypot(3.0, 4.0);
    double f = fma(2.5, 4.0, 1.25);
    printf("hypot=%.1f,fma=%.2f\n", h, f);
    return 0;
}
"#;
    let main_c_path = dir.join("libm_test.c");
    let main_bin = dir.join("libm_test");
    fs::write(&main_c_path, main_c).expect("write libm_test.c");

    let compile = compiler_cmd(gcc_path())
        .args(["-std=c23", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        .arg(&main_c_path)
        .arg("-lm")
        .arg("-o")
        .arg(&main_bin)
        .output()
        .expect("compile libm_test.c");
    assert!(
        compile.status.success(),
        "libm_test.c failed to compile/link against -lm:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&main_bin).output().expect("run libm_test");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "hypot=5.0,fma=11.25"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Test 4: Unsupported C constructs (variadics `...`, bitfields, unions, function-like macros)
/// produce warning diagnostics without panicking and preserve valid declarations.
#[test]
fn test_4_unsupported_constructs_emit_warnings_without_panicking() {
    let tricky_header = r#"
#define MAX(a, b) ((a) > (b) ? (a) : (b))
#define GOOD_LIMIT 64

typedef union RawWord {
    uint64_t u;
    double d;
} RawWord;

typedef struct PacketHeader {
    uint32_t version : 4;
    uint32_t flags : 12;
    uint16_t length;
} PacketHeader;

int log_printf(const char *fmt, ...);
uint16_t packet_len(const PacketHeader *hdr);
"#;

    let module = parse_c_header("tricky", tricky_header);

    // Should have warnings for function-like macro, union, bitfields, and variadic function.
    assert!(
        module.diagnostics.len() >= 4,
        "expected >= 4 warning diagnostics, got: {:?}",
        module.diagnostics
    );
    assert!(
        module
            .diagnostics
            .iter()
            .all(|d| d.severity == DiagnosticSeverity::Warning)
    );
    assert!(
        module
            .diagnostics
            .iter()
            .any(|d| d.message.contains("variadic"))
    );
    assert!(
        module
            .diagnostics
            .iter()
            .any(|d| d.message.contains("bitfield"))
    );
    assert!(
        module
            .diagnostics
            .iter()
            .any(|d| d.message.contains("union"))
    );

    // Valid declarations around unsupported constructs must still be parsed cleanly.
    assert_eq!(module.constants.len(), 1);
    assert_eq!(module.constants[0].name, "GOOD_LIMIT");
    assert_eq!(module.structs.len(), 1);
    assert_eq!(module.structs[0].effective_name(), "PacketHeader");
    assert_eq!(module.structs[0].fields.len(), 3);
    assert_eq!(module.functions.len(), 2);
    assert!(module.functions[0].is_variadic);
    assert!(!module.functions[1].is_variadic);
    assert_eq!(module.functions[1].name, "packet_len");
    assert_eq!(
        module.functions[1].params[0].ty,
        CType::Pointer {
            pointee: Box::new(CType::Named("PacketHeader".to_string())),
            is_const: true,
        }
    );
}

/// Test 5: Composite ABI types (`Slice<T>` and `Result<T, E>`) exported to C23
/// pass strict GCC 15 `-std=c23 -Wall -Wextra -Wpedantic -Werror` `_Static_assert` checks.
#[test]
fn test_5_composite_slice_and_result_abi_static_asserts_compile() {
    let target = TargetAbi::host();
    let config = CHeaderConfig::new("composite", target);

    let slice_u8 = AbiType::Slice(Box::new(AbiType::Primitive(PrimitiveType::U8)));
    let res_u64_i32 = AbiType::Result {
        ok: Box::new(AbiType::Primitive(PrimitiveType::U64)),
        err: Box::new(AbiType::Primitive(PrimitiveType::I32)),
    };

    let fns = vec![ExportedFn::extern_c(
        "composite",
        "parse_u64",
        vec![ExportedParam::by_value("bytes", slice_u8)],
        res_u64_i32,
    )];

    let exported = export_c_header(&config, &[], &fns).expect("export composite header");
    assert!(exported.header_source.contains("fermix_slice_u8_t"));
    assert!(exported.header_source.contains("const uint8_t* ptr;"));
    assert!(exported.header_source.contains("fermix_result_u64_i32_t"));

    let dir = make_temp_dir("test5");
    let header_path = dir.join("composite.h");
    fs::write(&header_path, &exported.header_source).expect("write composite.h");

    let check_c = r#"
#include "composite.h"
int main(void) {
    const uint8_t data[] = { 1U, 2U, 3U };
    fermix_slice_u8_t s = { .ptr = data, .len = sizeof(data) };
    fermix_result_u64_i32_t r = { .tag = 0, .payload = { .ok = 12345U } };
    return (s.ptr[2] == 3U && s.len == 3 && r.tag == 0 && r.payload.ok == 12345U) ? 0 : 1;
}
"#;
    let check_c_path = dir.join("check_composite.c");
    let check_bin = dir.join("check_composite");
    fs::write(&check_c_path, check_c).expect("write check_composite.c");

    let compile = compiler_cmd(gcc_path())
        .args(["-std=c23", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        .arg(&check_c_path)
        .arg("-o")
        .arg(&check_bin)
        .output()
        .expect("compile check_composite.c");
    assert!(
        compile.status.success(),
        "check_composite.c failed to compile:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&check_bin)
        .output()
        .expect("run check_composite");
    assert!(run.status.success());

    let _ = fs::remove_dir_all(&dir);
}

/// Test 6: Exported C23 header can be parsed back by `c_import` cleanly (roundtrip).
#[test]
fn test_6_bidirectional_roundtrip_export_then_import() {
    let target = TargetAbi::host();
    let config = CHeaderConfig::new("physics", target);

    let body_def = StructDef {
        module: "physics".to_string(),
        name: "RigidBody".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("mass", AbiType::Primitive(PrimitiveType::F64)),
            FieldDef::public("pos_x", AbiType::Primitive(PrimitiveType::F64)),
            FieldDef::public("pos_y", AbiType::Primitive(PrimitiveType::F64)),
            FieldDef::public("active", AbiType::Primitive(PrimitiveType::Bool)),
        ],
    };
    let body_layout = compute_frozen_layout(&body_def, &target).expect("body layout");

    let fns = vec![ExportedFn::extern_c(
        "physics",
        "body_step",
        vec![
            ExportedParam::mut_ptr("body", AbiType::FrozenStruct(body_layout)),
            ExportedParam::by_value("dt", AbiType::Primitive(PrimitiveType::F64)),
        ],
        AbiType::Primitive(PrimitiveType::Unit),
    )];

    let exported = export_c_header(&config, &[body_def], &fns).expect("export physics.h");
    // Strip `_Static_assert(...)` lines for C declaration import check or ensure parser skips them cleanly.
    let imported = import_c_header("physics", &exported.header_source);
    assert!(
        imported.module.diagnostics.is_empty(),
        "expected zero diagnostics on roundtrip of exported C23 header, got: {:?}",
        imported.module.diagnostics
    );

    assert!(
        imported
            .module
            .structs
            .iter()
            .any(|s| s.effective_name() == "RigidBody" && s.fields.len() == 4),
        "expected RigidBody to roundtrip: {:?}",
        imported.module.structs
    );
    assert!(
        imported
            .module
            .functions
            .iter()
            .any(|f| f.name == "body_step" && f.params.len() == 2),
        "expected body_step to roundtrip: {:?}",
        imported.module.functions
    );
    assert!(
        imported
            .fermix_source
            .contains("pub extern \"C\" fn body_step(inout body: RigidBody, dt: f64) -> unit;"),
        "unexpected roundtrip fermix:\n{}",
        imported.fermix_source
    );
}

/// Test 7: Verify C23 `FermixValueWitnessTable` / `fermix_vwt_t` ABI layout matches
/// `fermix_abi::FermixValueWitnessTable` byte-for-byte, including P2 move witnesses
/// (`init_with_take` and `assign_with_take`), and validate zero-copy move semantics.
#[test]
fn test_7_vwt_move_witnesses_c23_abi_layout_and_zero_copy_semantics() {
    use fermix_abi::FermixValueWitnessTable;

    let target = TargetAbi::host();
    let config = CHeaderConfig::new("move_test", target).with_abi_version(AbiVersion::V1_1);

    let buf_def = StructDef {
        module: "move_test".to_string(),
        name: "Buffer".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![
            FieldDef::public("len", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::private("heap_ptr", AbiType::Ptr),
        ],
    };

    let exported = export_c_header(&config, &[buf_def], &[]).expect("export move_test.h");
    assert!(
        exported
            .header_source
            .contains("void (*init_with_take)(void* dst, void* src);")
    );
    assert!(
        exported
            .header_source
            .contains("void (*assign_with_take)(void* dst, void* src);")
    );
    assert!(
        exported
            .header_source
            .contains("typedef fermix_vwt_t FermixValueWitnessTable;")
    );

    let vwt = &exported.value_witness_tables[0];
    assert!(exported.header_source.contains(&vwt.init_with_take_symbol));
    assert!(
        exported
            .header_source
            .contains(&vwt.assign_with_take_symbol)
    );

    let rust_size = core::mem::size_of::<FermixValueWitnessTable>();
    let rust_align = core::mem::align_of::<FermixValueWitnessTable>();
    let off_destroy = core::mem::offset_of!(FermixValueWitnessTable, destroy);
    let off_init_take = core::mem::offset_of!(FermixValueWitnessTable, init_with_take);
    let off_assign_take = core::mem::offset_of!(FermixValueWitnessTable, assign_with_take);

    let dir = make_temp_dir("test7_vwt_move");
    let header_path = dir.join("move_test.h");
    fs::write(&header_path, &exported.header_source).expect("write move_test.h");

    let c_code = format!(
        r#"
#include "move_test.h"
#include <stdlib.h>
#include <stdio.h>
#include <string.h>

_Static_assert(sizeof(FermixValueWitnessTable) == {rust_size}, "VWT size mismatch");
_Static_assert(alignof(FermixValueWitnessTable) == {rust_align}, "VWT align mismatch");
_Static_assert(offsetof(FermixValueWitnessTable, destroy) == {off_destroy}, "destroy offset mismatch");
_Static_assert(offsetof(FermixValueWitnessTable, init_with_take) == {off_init_take}, "init_with_take offset mismatch");
_Static_assert(offsetof(FermixValueWitnessTable, assign_with_take) == {off_assign_take}, "assign_with_take offset mismatch");

struct Buffer {{
    uint64_t len;
    void* heap_ptr;
}};

static uint64_t g_copy_count = 0;
static uint64_t g_destroy_count = 0;

static void buf_init(void* dst) {{
    struct Buffer* b = (struct Buffer*)dst;
    b->len = 64;
    b->heap_ptr = malloc(64);
}}

static void buf_copy(void* dst, const void* src) {{
    g_copy_count += 1;
    struct Buffer* d = (struct Buffer*)dst;
    const struct Buffer* s = (const struct Buffer*)src;
    d->len = s->len;
    d->heap_ptr = malloc((size_t)s->len);
    memcpy(d->heap_ptr, s->heap_ptr, (size_t)s->len);
}}

static void buf_destroy(void* ptr) {{
    struct Buffer* b = (struct Buffer*)ptr;
    free(b->heap_ptr);
    b->heap_ptr = nullptr;
    b->len = 0;
    g_destroy_count += 1;
}}

static void buf_init_with_take(void* dst, void* src) {{
    struct Buffer* d = (struct Buffer*)dst;
    struct Buffer* s = (struct Buffer*)src;
    *d = *s;
    s->heap_ptr = nullptr;
    s->len = 0;
}}

static void buf_assign_with_take(void* dst, void* src) {{
    if (dst == src) {{
        return;
    }}
    buf_destroy(dst);
    buf_init_with_take(dst, src);
}}

static const FermixValueWitnessTable BUF_VWT = {{
    .magic = FERMIX_VWT_MAGIC,
    .abi_major = 1,
    .abi_minor = 1,
    .size = sizeof(struct Buffer),
    .stride = sizeof(struct Buffer),
    .align = alignof(struct Buffer),
    .flags = 0xDU,
    .init_default = buf_init,
    .init_with_copy = buf_copy,
    .assign_with_copy = buf_copy,
    .destroy = buf_destroy,
    .init_with_take = buf_init_with_take,
    .assign_with_take = buf_assign_with_take,
}};

int main(void) {{
    struct Buffer a, b, c;
    BUF_VWT.init_default(&a);
    void* ptr_a = a.heap_ptr;

    BUF_VWT.init_with_take(&b, &a);
    if (b.heap_ptr != ptr_a || a.heap_ptr != nullptr || g_copy_count != 0 || g_destroy_count != 0) {{
        return 1;
    }}

    BUF_VWT.init_default(&c);
    void* ptr_c = c.heap_ptr;
    BUF_VWT.assign_with_take(&b, &c);
    if (b.heap_ptr != ptr_c || c.heap_ptr != nullptr || g_copy_count != 0 || g_destroy_count != 1) {{
        return 2;
    }}

    /* Self-move must be a no-op */
    BUF_VWT.assign_with_take(&b, &b);
    if (b.heap_ptr != ptr_c || g_destroy_count != 1) {{
        return 3;
    }}

    BUF_VWT.destroy(&b);
    if (g_copy_count != 0 || g_destroy_count != 2) {{
        return 4;
    }}

    printf("C23_MOVE_OK:copies=%llu,destroys=%llu\n",
           (unsigned long long)g_copy_count,
           (unsigned long long)g_destroy_count);
    return 0;
}}
"#
    );

    let c_path = dir.join("check_vwt_move.c");
    let bin_path = dir.join("check_vwt_move");
    fs::write(&c_path, c_code).expect("write check_vwt_move.c");

    let compile = compiler_cmd(gcc_path())
        .args(["-std=c23", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        .arg(&c_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("compile check_vwt_move.c");
    assert!(
        compile.status.success(),
        "check_vwt_move.c failed to compile:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&bin_path)
        .output()
        .expect("run check_vwt_move");
    assert!(
        run.status.success(),
        "check_vwt_move exited with {:?}: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "C23_MOVE_OK:copies=0,destroys=2"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_8_enum_abi_c23_header_and_static_asserts() {
    let target = TargetAbi::host();
    let config = CHeaderConfig::new("http_codec", target);

    let method_def = EnumDef {
        module: "http_codec".to_string(),
        name: "HttpMethod".to_string(),
        variants: vec![
            EnumVariantDef::unit("Get", 0),
            EnumVariantDef::unit("Post", 1),
            EnumVariantDef::unit("Put", 2),
            EnumVariantDef::unit("Delete", 3),
        ],
    };
    let err_def = EnumDef {
        module: "http_codec".to_string(),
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
    assert_eq!(method_layout.size, 8);
    assert_eq!(method_layout.align, 4);
    assert_eq!(method_layout.payload_offset, 4);
    assert_eq!(err_layout.size, 24);
    assert_eq!(err_layout.align, 8);
    assert_eq!(err_layout.payload_offset, 8);

    let req_def = StructDef {
        module: "http_codec".to_string(),
        name: "RequestHead".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("method", AbiType::Enum(method_layout.clone())),
            FieldDef::public("content_len", AbiType::Primitive(PrimitiveType::U64)),
        ],
    };
    let req_layout = compute_frozen_layout(&req_def, &target).expect("req layout");

    let fns = vec![ExportedFn::extern_c(
        "http_codec",
        "parse_head",
        vec![ExportedParam::by_value(
            "code",
            AbiType::Primitive(PrimitiveType::I32),
        )],
        AbiType::Result {
            ok: Box::new(AbiType::FrozenStruct(req_layout)),
            err: Box::new(AbiType::Enum(err_layout)),
        },
    )];

    let exported = export_c_header_with_enums(&config, &[req_def], &[method_def, err_def], &fns)
        .expect("export_c_header_with_enums");
    assert!(exported.header_source.contains("typedef struct HttpMethod"));
    assert!(exported.header_source.contains("typedef struct HttpErr"));
    assert!(
        exported
            .header_source
            .contains("#define HttpMethod_Post UINT32_C(1)")
    );
    assert!(
        exported
            .header_source
            .contains("#define HttpErr_TooLarge UINT32_C(2)")
    );

    let dir = make_temp_dir("test8_enum_c23");
    let header_path = dir.join("http_codec.h");
    fs::write(&header_path, &exported.header_source).expect("write header");

    let c_path = dir.join("test_enum.c");
    let bin_path = dir.join("test_enum");
    fs::write(
        &c_path,
        r#"
#include "http_codec.h"
#include <assert.h>

fermix_result_frozen_http_codec_RequestHead__enum_http_codec_HttpErr__t parse_head(int32_t code) {
    fermix_result_frozen_http_codec_RequestHead__enum_http_codec_HttpErr__t res = {0};
    if (code == 0) {
        res.tag = 0;
        res.payload.ok = (RequestHead){
            .method = (HttpMethod){ .tag = HttpMethod_Post, .payload = { ._fermix_unit = 0 } },
            .content_len = 512,
        };
    } else if (code == 1) {
        res.tag = 1;
        res.payload.err = (HttpErr){
            .tag = HttpErr_BadHeader,
            .payload = { .v_BadHeader = { .f0 = -42 } },
        };
    } else {
        res.tag = 1;
        res.payload.err = (HttpErr){
            .tag = HttpErr_TooLarge,
            .payload = { .v_TooLarge = { .size = 4096, .limit = 1024 } },
        };
    }
    return res;
}

int main(void) {
    auto ok = parse_head(0);
    assert(ok.tag == 0);
    assert(ok.payload.ok.method.tag == HttpMethod_Post);
    assert(ok.payload.ok.content_len == 512);

    auto e1 = parse_head(1);
    assert(e1.tag == 1);
    assert(e1.payload.err.tag == HttpErr_BadHeader);
    assert(e1.payload.err.payload.v_BadHeader.f0 == -42);

    auto e2 = parse_head(2);
    assert(e2.tag == 1);
    assert(e2.payload.err.tag == HttpErr_TooLarge);
    assert(e2.payload.err.payload.v_TooLarge.size == 4096);
    assert(e2.payload.err.payload.v_TooLarge.limit == 1024);
    return 0;
}
"#,
    )
    .expect("write test_enum.c");

    let gcc_out = compiler_cmd(gcc_path())
        .args([
            "-std=c23",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-I",
            dir.to_str().unwrap(),
            "-o",
        ])
        .arg(&bin_path)
        .arg(&c_path)
        .output()
        .expect("run gcc");
    assert!(
        gcc_out.status.success(),
        "gcc failed:
stdout: {}
stderr: {}",
        String::from_utf8_lossy(&gcc_out.stdout),
        String::from_utf8_lossy(&gcc_out.stderr)
    );

    let run_out = Command::new(&bin_path).output().expect("run test_enum");
    assert!(run_out.status.success(), "test_enum failed");
    let _ = fs::remove_dir_all(&dir);
}
