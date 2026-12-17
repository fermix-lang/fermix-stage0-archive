//! Deterministic Fermix -> C23/C++23 `.h` header generator.
//!
//! Consumes `fermix_abi::StructDef` (`frozen` and `resilient`), `TargetAbi`, and
//! [`ExportedFn`] declarations to emit strict C23/C++23 headers with:
//! - `#pragma once`, `<stdint.h>`, `<stddef.h>`, `<stdbool.h>`, and `extern "C"` guards
//! - Exact `typedef struct` definitions for `frozen` structs accompanied by
//!   `_Static_assert(sizeof(...) == ...)` and `_Static_assert(offsetof(...) == ...)`
//! - Opaque handles (`typedef struct Foo Foo;`), `fermix_vwt_t` ValueWitnessTable
//!   accessors, lifecycle prototypes, and public field getter/setter prototypes
//!   for `resilient` structs.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;

use fermix_abi::{
    AbiModule, AbiParamMode, AbiType, AbiTypeKind, EnumDef, EnumLayout, FERMIX_VWT_MAGIC,
    FrozenStructLayout, LayoutError, PrimitiveType, StructDef, StructResilience, SymbolKey,
    SymbolKind, TargetAbi, ValueWitnessTable, build_value_witness_table, compute_enum_layout,
    compute_frozen_layout, compute_result_layout, compute_slice_layout, mangle_symbol,
};

use crate::types::{CHeaderConfig, CHeaderStandard, ExportedFn, ExportedParam, ParamPassMode};

/// Errors that can occur while exporting a C23 header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    Layout(LayoutError),
    InvalidSignature { fn_name: String, detail: String },
}

impl From<LayoutError> for ExportError {
    fn from(err: LayoutError) -> Self {
        Self::Layout(err)
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(err) => write!(f, "ABI layout error during C header export: {err}"),
            Self::InvalidSignature { fn_name, detail } => {
                write!(f, "invalid C export signature for `{fn_name}`: {detail}")
            }
        }
    }
}

impl std::error::Error for ExportError {}

/// Complete result of exporting a Fermix module to a C23/C++23 header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedHeader {
    /// Strict C23/C++23 `.h` header source code.
    pub header_source: String,
    /// Computed layouts for all exported `frozen struct` definitions.
    pub frozen_layouts: Vec<FrozenStructLayout>,
    /// Computed layouts for all exported `enum` definitions.
    pub enum_layouts: Vec<EnumLayout>,
    /// Computed `ValueWitnessTable` descriptors for all exported `resilient struct` definitions.
    pub value_witness_tables: Vec<ValueWitnessTable>,
    /// Pairs of `(logical_name, c_symbol_name)` for all exported functions.
    pub exported_symbols: Vec<(String, String)>,
}

/// Projects a canonical [`AbiModule`] SSOT directly into a strict C23/C++23 header.
///
/// Uses an exhaustive `match` over [`AbiTypeKind`] (without wildcards) so any new
/// ABI type kind requires explicit C header projection support at compile time.
fn normalize_compact_unit_enum_type(ty: &mut AbiType) {
    match ty {
        AbiType::Enum(el) => {
            if el.variants.iter().all(|v| v.fields.is_empty()) {
                el.size = 4;
                el.align = 4;
                el.payload_size = 0;
                el.payload_align = 1;
            }
        }
        AbiType::Array { elem, .. } | AbiType::Slice(elem) => {
            normalize_compact_unit_enum_type(elem);
        }
        AbiType::Result { ok, err } => {
            normalize_compact_unit_enum_type(ok);
            normalize_compact_unit_enum_type(err);
        }
        AbiType::FrozenStruct(fl) => {
            for f in &mut fl.fields {
                normalize_compact_unit_enum_type(&mut f.ty);
            }
        }
        AbiType::Primitive(_) | AbiType::Ptr | AbiType::ResilientRef { .. } => {}
    }
}

pub fn export_abi_module_c_header(
    config: &CHeaderConfig,
    module: &AbiModule,
) -> Result<ExportedHeader, ExportError> {
    let mut structs = module.structs.clone();
    for s in &mut structs {
        for f in &mut s.fields {
            normalize_compact_unit_enum_type(&mut f.ty);
        }
    }
    let mut exported_fns = Vec::new();
    for func in &module.functions {
        if !func.is_export_c && !func.is_export_abi && !func.is_pub {
            continue;
        }
        let mut params = Vec::with_capacity(func.params.len());
        for param in &func.params {
            let mut pty = param.ty.clone();
            normalize_compact_unit_enum_type(&mut pty);
            match param.kind() {
                AbiTypeKind::Slice => {
                    if matches!(&pty, AbiType::Slice(_)) {
                        let sp = match param.mode {
                            AbiParamMode::Inout => {
                                ExportedParam::mut_slice_ptr_len(&param.name, pty)
                            }
                            AbiParamMode::Let | AbiParamMode::Sink => {
                                ExportedParam::const_slice_ptr_len(&param.name, pty)
                            }
                        };
                        params.push(sp);
                    } else {
                        params.push(ExportedParam::by_value(&param.name, pty));
                    }
                }
                AbiTypeKind::Prim
                | AbiTypeKind::FixedArray
                | AbiTypeKind::Enum
                | AbiTypeKind::Ptr => {
                    params.push(ExportedParam::by_value(&param.name, pty));
                }
                AbiTypeKind::Inout => {
                    params.push(ExportedParam::mut_ptr(&param.name, pty));
                }
                AbiTypeKind::Struct => {
                    let ep = if matches!(pty, AbiType::ResilientRef { .. }) {
                        match param.mode {
                            AbiParamMode::Inout => ExportedParam::mut_ptr(&param.name, pty),
                            AbiParamMode::Let | AbiParamMode::Sink => {
                                ExportedParam::const_ptr(&param.name, pty)
                            }
                        }
                    } else {
                        ExportedParam::by_value(&param.name, pty)
                    };
                    params.push(ep);
                }
            }
        }
        let mut ret_ty = func.ret.clone();
        normalize_compact_unit_enum_type(&mut ret_ty);
        let efn = if func.is_export_c || (func.is_pub && !func.is_export_abi) {
            ExportedFn::extern_c(&func.module, &func.name, params, ret_ty)
        } else {
            ExportedFn::mangled(&func.module, &func.name, params, ret_ty)
        };
        exported_fns.push(efn);
    }
    export_c_header_impl(config, &structs, &module.enums, &exported_fns, true)
}

/// Generates a strict C23/C++23 header from `fermix-abi` struct definitions and exported functions.
pub fn export_c_header(
    config: &CHeaderConfig,
    structs: &[StructDef],
    functions: &[ExportedFn],
) -> Result<ExportedHeader, ExportError> {
    export_c_header_with_enums(config, structs, &[], functions)
}

/// Generates a strict C23/C++23 header from `fermix-abi` struct and enum definitions and exported functions.
pub fn export_c_header_with_enums(
    config: &CHeaderConfig,
    structs: &[StructDef],
    enums: &[EnumDef],
    functions: &[ExportedFn],
) -> Result<ExportedHeader, ExportError> {
    export_c_header_impl(config, structs, enums, functions, false)
}

fn export_c_header_impl(
    config: &CHeaderConfig,
    structs: &[StructDef],
    enums: &[EnumDef],
    functions: &[ExportedFn],
    compact_unit_enums: bool,
) -> Result<ExportedHeader, ExportError> {
    let mut frozen_layouts = Vec::new();
    let mut value_witness_tables = Vec::new();

    for def in structs {
        match def.resilience {
            StructResilience::Frozen => {
                let layout = compute_frozen_layout(def, &config.target)?;
                frozen_layouts.push(layout);
            }
            StructResilience::Resilient => {
                let vwt = build_value_witness_table(def, config.abi_version, &config.target)?;
                value_witness_tables.push(vwt);
            }
        }
    }

    let mut enum_layouts = Vec::with_capacity(enums.len());
    for def in enums {
        let mut el = compute_enum_layout(def, &config.target)?;
        if compact_unit_enums && el.variants.iter().all(|v| v.fields.is_empty()) {
            el.size = 4;
            el.align = 4;
            el.payload_size = 0;
            el.payload_align = 1;
        }
        enum_layouts.push(el);
    }

    // Collect any auxiliary `Slice<T>` or `Result<T, E>` typedefs needed.
    let mut aux_defs: BTreeMap<String, String> = BTreeMap::new();
    for elayout in &enum_layouts {
        for v in &elayout.variants {
            for f in &v.fields {
                collect_aux_types(
                    &f.ty,
                    &config.target,
                    config.emit_static_asserts,
                    &mut aux_defs,
                )?;
            }
        }
    }
    for layout in &frozen_layouts {
        for field in &layout.fields {
            collect_aux_types(
                &field.ty,
                &config.target,
                config.emit_static_asserts,
                &mut aux_defs,
            )?;
        }
    }
    for vwt in &value_witness_tables {
        for field in &vwt.public_fields {
            collect_aux_types(
                &field.ty,
                &config.target,
                config.emit_static_asserts,
                &mut aux_defs,
            )?;
        }
    }
    for func in functions {
        for param in &func.params {
            if matches!(
                param.pass_mode,
                ParamPassMode::ConstSlicePtrLen | ParamPassMode::MutSlicePtrLen
            ) && let AbiType::Slice(elem) = &param.ty
            {
                collect_aux_types(
                    elem,
                    &config.target,
                    config.emit_static_asserts,
                    &mut aux_defs,
                )?;
            } else {
                collect_aux_types(
                    &param.ty,
                    &config.target,
                    config.emit_static_asserts,
                    &mut aux_defs,
                )?;
            }
        }
        collect_aux_types(
            &func.ret,
            &config.target,
            config.emit_static_asserts,
            &mut aux_defs,
        )?;
    }

    let mut out = String::new();
    let _ = writeln!(out, "/*");
    let _ = writeln!(
        out,
        " * Auto-generated Fermix C23/C++23 FFI header for module `{}`",
        config.module_name
    );
    let _ = writeln!(
        out,
        " * ABI Version: {} | Target: {}",
        config.abi_version, config.target.triple
    );
    let _ = writeln!(out, " */");
    let guard_ident: String = config
        .module_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if config.c_std == CHeaderStandard::C89 {
        let _ = writeln!(out, "#ifndef FERMIX_HDR_{guard_ident}_H");
        let _ = writeln!(out, "#define FERMIX_HDR_{guard_ident}_H");
    } else {
        let _ = writeln!(out, "#pragma once");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "#include <stdint.h>");
    let _ = writeln!(out, "#include <stddef.h>");
    if config.c_std == CHeaderStandard::C89 {
        let _ = writeln!(
            out,
            "#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 199901L"
        );
        let _ = writeln!(out, "#include <stdbool.h>");
        let _ = writeln!(out, "#elif !defined(__cplusplus) && !defined(bool)");
        let _ = writeln!(out, "typedef unsigned char fmx_bool;");
        let _ = writeln!(out, "#define bool fmx_bool");
        let _ = writeln!(out, "#define true 1");
        let _ = writeln!(out, "#define false 0");
        let _ = writeln!(out, "#endif");
    } else {
        let _ = writeln!(out, "#include <stdbool.h>");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifndef FMX_RESTRICT");
    let _ = writeln!(
        out,
        "#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 199901L"
    );
    let _ = writeln!(out, "#define FMX_RESTRICT restrict");
    let _ = writeln!(out, "#else");
    let _ = writeln!(out, "#define FMX_RESTRICT");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "#ifndef _Static_assert");
    let _ = writeln!(out, "#define _Static_assert static_assert");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out, "extern \"C\" {{");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);

    if config.freestanding {
        let _ = writeln!(out, "/* Fermix ABI v1.0 RC freestanding trap contract */");
        let _ = writeln!(out, "#ifndef FMX_TRAP_OOB");
        let _ = writeln!(out, "#define FMX_TRAP_OOB 1");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out, "#ifndef FMX_TRAP_CONTRACT");
        let _ = writeln!(out, "#define FMX_TRAP_CONTRACT 2");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out, "#ifndef FMX_TRAP_UNREACHABLE");
        let _ = writeln!(out, "#define FMX_TRAP_UNREACHABLE 3");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out, "#ifndef FMX_TRAP_AUDIT");
        let _ = writeln!(out, "#define FMX_TRAP_AUDIT 4");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out, "#ifndef FMX_TRAP_ARITH");
        let _ = writeln!(out, "#define FMX_TRAP_ARITH 5");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out, "#ifndef FMX_TRAP_DECLARED");
        let _ = writeln!(out, "#define FMX_TRAP_DECLARED");
        let _ = writeln!(out, "void fermix_trap(uint32_t trap_code);");
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out);
    }

    // Emit canonical `fermix_vwt_t` when resilient structs are present or explicitly requested.
    if config.always_emit_vwt_typedef || !value_witness_tables.is_empty() {
        emit_vwt_typedef(&mut out);
    }

    // Forward-declare resilient opaque handles first so frozen structs or functions can hold pointers.
    if !value_witness_tables.is_empty() {
        let _ = writeln!(out, "/* Resilient struct opaque handles */");
        for vwt in &value_witness_tables {
            let _ = writeln!(out, "typedef struct {0} {0};", vwt.name);
        }
        let _ = writeln!(out);
    }

    // Emit `Slice`, `frozen struct`, `enum`, and `Result` definitions in dependency order.
    let mut emitted_types = std::collections::HashSet::new();
    for layout in &frozen_layouts {
        emit_type_with_deps(
            &AbiType::FrozenStruct(layout.clone()),
            &config.target,
            config.emit_static_asserts && config.c_std == CHeaderStandard::C23,
            config.c_std,
            &mut emitted_types,
            &mut out,
        )?;
    }
    for elayout in &enum_layouts {
        emit_type_with_deps(
            &AbiType::Enum(elayout.clone()),
            &config.target,
            config.emit_static_asserts && config.c_std == CHeaderStandard::C23,
            config.c_std,
            &mut emitted_types,
            &mut out,
        )?;
    }
    for func in functions {
        for param in &func.params {
            if matches!(
                param.pass_mode,
                ParamPassMode::ConstSlicePtrLen | ParamPassMode::MutSlicePtrLen
            ) && let AbiType::Slice(elem) = &param.ty
            {
                emit_type_with_deps(
                    elem,
                    &config.target,
                    config.emit_static_asserts && config.c_std == CHeaderStandard::C23,
                    config.c_std,
                    &mut emitted_types,
                    &mut out,
                )?;
            } else {
                emit_type_with_deps(
                    &param.ty,
                    &config.target,
                    config.emit_static_asserts && config.c_std == CHeaderStandard::C23,
                    config.c_std,
                    &mut emitted_types,
                    &mut out,
                )?;
            }
        }
        emit_type_with_deps(
            &func.ret,
            &config.target,
            config.emit_static_asserts && config.c_std == CHeaderStandard::C23,
            config.c_std,
            &mut emitted_types,
            &mut out,
        )?;
    }
    for vwt in &value_witness_tables {
        for field in &vwt.public_fields {
            emit_type_with_deps(
                &field.ty,
                &config.target,
                config.emit_static_asserts && config.c_std == CHeaderStandard::C23,
                config.c_std,
                &mut emitted_types,
                &mut out,
            )?;
        }
    }
    let _ = aux_defs; // aux_defs validation already ran above

    // Emit `resilient struct` ValueWitnessTable accessors, lifecycle functions, and public field accessors.
    if !value_witness_tables.is_empty() {
        let _ = writeln!(
            out,
            "/* ABI-resilient struct ValueWitnessTable & accessors */"
        );
        for vwt in &value_witness_tables {
            emit_resilient_accessors(&mut out, vwt);
        }
    }

    // Emit exported function prototypes.
    let mut exported_symbols = Vec::with_capacity(functions.len());
    if !functions.is_empty() {
        let _ = writeln!(out, "/* Exported Fermix functions */");
        for func in functions {
            let sym = resolve_fn_symbol(func, config.abi_version);
            emit_exported_fn(&mut out, func, &sym)?;
            exported_symbols.push((func.name.clone(), sym));
        }
    }

    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "}} /* extern \"C\" */");
    let _ = writeln!(out, "#endif");
    if config.c_std == CHeaderStandard::C89 {
        let _ = writeln!(out, "#endif /* FERMIX_HDR_{guard_ident}_H */");
    }

    Ok(ExportedHeader {
        header_source: out,
        frozen_layouts,
        enum_layouts,
        value_witness_tables,
        exported_symbols,
    })
}

fn emit_vwt_typedef(out: &mut String) {
    let _ = writeln!(out, "/* Fermix ValueWitnessTable magic: \"FMX1\" */");
    let _ = writeln!(
        out,
        "#define FERMIX_VWT_MAGIC UINT32_C(0x{FERMIX_VWT_MAGIC:08X})"
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "typedef struct fermix_vwt {{");
    let _ = writeln!(out, "    uint32_t magic;");
    let _ = writeln!(out, "    uint16_t abi_major;");
    let _ = writeln!(out, "    uint16_t abi_minor;");
    let _ = writeln!(out, "    size_t size;");
    let _ = writeln!(out, "    size_t stride;");
    let _ = writeln!(out, "    size_t align;");
    let _ = writeln!(out, "    uint32_t flags;");
    let _ = writeln!(out, "    void (*init_default)(void* dst);");
    let _ = writeln!(
        out,
        "    void (*init_with_copy)(void* dst, const void* src);"
    );
    let _ = writeln!(
        out,
        "    void (*assign_with_copy)(void* dst, const void* src);"
    );
    let _ = writeln!(out, "    void (*destroy)(void* ptr);");
    let _ = writeln!(out, "    void (*init_with_take)(void* dst, void* src);");
    let _ = writeln!(out, "    void (*assign_with_take)(void* dst, void* src);");
    let _ = writeln!(out, "}} fermix_vwt_t;");
    let _ = writeln!(out, "typedef fermix_vwt_t FermixValueWitnessTable;");
    let _ = writeln!(out);
}

fn emit_frozen_struct(out: &mut String, layout: &FrozenStructLayout, emit_asserts: bool) {
    let _ = writeln!(out, "typedef struct {} {{", layout.name);
    if layout.fields.is_empty() {
        let _ = writeln!(out, "    uint8_t _fermix_empty_pad;");
    } else {
        for field in &layout.fields {
            let decl = format_c_field_decl(&field.name, &field.ty);
            let _ = writeln!(out, "    {decl};");
        }
    }
    let _ = writeln!(out, "}} {};", layout.name);

    if emit_asserts {
        let c_size = layout.c_storage_size();
        let _ = writeln!(
            out,
            "_Static_assert(sizeof({}) == {c_size}, \"Fermix ABI size mismatch for {}\");",
            layout.name, layout.name
        );
        let _ = writeln!(
            out,
            "_Static_assert(alignof({}) == {}, \"Fermix ABI align mismatch for {}\");",
            layout.name, layout.align, layout.name
        );
        for field in &layout.fields {
            let _ = writeln!(
                out,
                "_Static_assert(offsetof({}, {}) == {}, \"Fermix ABI offset mismatch for {}.{}\");",
                layout.name, field.name, field.offset, layout.name, field.name
            );
        }
    }
    let _ = writeln!(out);
}

fn emit_resilient_accessors(out: &mut String, vwt: &ValueWitnessTable) {
    let name = &vwt.name;
    let _ = writeln!(
        out,
        "/* Resilient type `{}::{}` (ABI v{}) */",
        vwt.module, name, vwt.abi_version
    );
    let _ = writeln!(out, "const fermix_vwt_t* {}(void);", vwt.vwt_symbol);
    let _ = writeln!(out, "void {}({name}* dst);", vwt.init_default_symbol);
    let _ = writeln!(
        out,
        "void {}({name}* dst, const {name}* src);",
        vwt.init_with_copy_symbol
    );
    let _ = writeln!(
        out,
        "void {}({name}* dst, const {name}* src);",
        vwt.assign_with_copy_symbol
    );
    let _ = writeln!(out, "void {}({name}* ptr);", vwt.destroy_symbol);
    let _ = writeln!(
        out,
        "void {}({name}* dst, {name}* src);",
        vwt.init_with_take_symbol
    );
    let _ = writeln!(
        out,
        "void {}({name}* dst, {name}* src);",
        vwt.assign_with_take_symbol
    );

    for field in &vwt.public_fields {
        let c_ty = c_type_name(&field.ty);
        let _ = writeln!(out, "{c_ty} {}(const {name}* self);", field.getter_symbol);
        let _ = writeln!(
            out,
            "void {}({name}* self, {c_ty} value);",
            field.setter_symbol
        );
    }
    let _ = writeln!(out);
}

fn resolve_fn_symbol(func: &ExportedFn, abi_version: fermix_abi::AbiVersion) -> String {
    if let Some(sym) = &func.c_symbol {
        return sym.clone();
    }
    let module_path: Vec<String> = func
        .module
        .split("::")
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    let param_sig: Vec<String> = func
        .params
        .iter()
        .map(|p| match p.pass_mode {
            ParamPassMode::ByValue => p.ty.fingerprint(),
            ParamPassMode::ConstPtr => format!("const_ptr<{}>", p.ty.fingerprint()),
            ParamPassMode::MutPtr => format!("mut_ptr<{}>", p.ty.fingerprint()),
            ParamPassMode::ConstSlicePtrLen => format!("const_slice<{}>", p.ty.fingerprint()),
            ParamPassMode::MutSlicePtrLen => format!("mut_slice<{}>", p.ty.fingerprint()),
        })
        .collect();
    let signature = format!("({})->{}", param_sig.join(","), func.ret.fingerprint());
    let key = SymbolKey {
        module_path,
        name: func.name.clone(),
        abi_version,
        pin_minor_version: false,
        signature,
        kind: SymbolKind::Function,
    };
    mangle_symbol(&key)
}

fn emit_exported_fn(
    out: &mut String,
    func: &ExportedFn,
    c_symbol: &str,
) -> Result<(), ExportError> {
    if matches!(func.ret, AbiType::ResilientRef { .. }) {
        return Err(ExportError::InvalidSignature {
            fn_name: func.name.clone(),
            detail: "resilient structs cannot be returned directly by value in C ABI; pass an out-pointer parameter instead".to_string(),
        });
    }

    if let Some(doc) = &func.doc {
        let _ = writeln!(out, "/* {doc} */");
    }

    let ret_str = c_type_name(&func.ret);
    let params_str = if func.params.is_empty() {
        "void".to_string()
    } else {
        let mut rendered = Vec::with_capacity(func.params.len());
        for p in &func.params {
            rendered.push(format_exported_param(p, &func.name)?);
        }
        rendered.join(", ")
    };

    let _ = writeln!(out, "{ret_str} {c_symbol}({params_str});");
    let _ = writeln!(out);
    Ok(())
}

fn format_exported_param(param: &ExportedParam, fn_name: &str) -> Result<String, ExportError> {
    if matches!(param.ty, AbiType::ResilientRef { .. }) && param.pass_mode == ParamPassMode::ByValue
    {
        return Err(ExportError::InvalidSignature {
            fn_name: fn_name.to_string(),
            detail: format!(
                "resilient parameter `{}` must use ConstPtr or MutPtr passing mode",
                param.name
            ),
        });
    }

    let base = match &param.ty {
        AbiType::ResilientRef { name, .. } => name.clone(),
        other => c_type_name(other),
    };

    let formatted = match param.pass_mode {
        ParamPassMode::ByValue => format!("{base} {}", param.name),
        ParamPassMode::ConstPtr => {
            if matches!(param.ty, AbiType::Ptr) {
                format!("const void* {}", param.name)
            } else {
                format!("const {base}* {}", param.name)
            }
        }
        ParamPassMode::MutPtr => {
            if matches!(param.ty, AbiType::Ptr) {
                format!("void* {}", param.name)
            } else {
                format!("{base}* {}", param.name)
            }
        }
        ParamPassMode::ConstSlicePtrLen => {
            if let AbiType::Slice(elem) = &param.ty {
                let elem_c = c_type_name(elem);
                format!(
                    "const {elem_c} * FMX_RESTRICT {}_ptr, size_t {}_len",
                    param.name, param.name
                )
            } else {
                format!("const {base}* {}", param.name)
            }
        }
        ParamPassMode::MutSlicePtrLen => {
            if let AbiType::Slice(elem) = &param.ty {
                let elem_c = c_type_name(elem);
                format!(
                    "{elem_c} * FMX_RESTRICT {}_ptr, size_t {}_len",
                    param.name, param.name
                )
            } else {
                format!("{base}* {}", param.name)
            }
        }
    };
    Ok(formatted)
}

fn format_c_field_decl(field_name: &str, ty: &AbiType) -> String {
    match ty {
        AbiType::Array { elem, len } => format!("{} {field_name}[{len}]", c_type_name(elem)),
        AbiType::Primitive(PrimitiveType::Unit) => format!("uint8_t {field_name}"),
        other => format!("{} {field_name}", c_type_name(other)),
    }
}

fn c_type_name(ty: &AbiType) -> String {
    match ty {
        AbiType::Primitive(p) => match p {
            PrimitiveType::Unit => "void".to_string(),
            PrimitiveType::Bool => "bool".to_string(),
            PrimitiveType::I8 => "int8_t".to_string(),
            PrimitiveType::U8 => "uint8_t".to_string(),
            PrimitiveType::I16 => "int16_t".to_string(),
            PrimitiveType::U16 => "uint16_t".to_string(),
            PrimitiveType::I32 => "int32_t".to_string(),
            PrimitiveType::U32 => "uint32_t".to_string(),
            PrimitiveType::I64 => "int64_t".to_string(),
            PrimitiveType::U64 => "uint64_t".to_string(),
            PrimitiveType::Isize => "ptrdiff_t".to_string(),
            PrimitiveType::Usize => "size_t".to_string(),
            PrimitiveType::F32 => "float".to_string(),
            PrimitiveType::F64 => "double".to_string(),
        },
        AbiType::Ptr => "void*".to_string(),
        AbiType::Slice(elem) => format!("fermix_slice_{}_t", sanitize_type_ident(elem)),
        AbiType::Result { ok, err } => {
            format!(
                "fermix_result_{}_{}_t",
                sanitize_type_ident(ok),
                sanitize_type_ident(err)
            )
        }
        AbiType::Array { elem, len } => {
            format!("fermix_array_{}_{len}_t", sanitize_type_ident(elem))
        }
        AbiType::FrozenStruct(layout) => layout.name.clone(),
        AbiType::Enum(layout) => layout.name.clone(),
        AbiType::ResilientRef { name, .. } => format!("{name}*"),
    }
}

fn sanitize_type_ident(ty: &AbiType) -> String {
    ty.fingerprint()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn collect_aux_types(
    ty: &AbiType,
    target: &TargetAbi,
    emit_asserts: bool,
    aux_defs: &mut BTreeMap<String, String>,
) -> Result<(), LayoutError> {
    match ty {
        AbiType::Slice(elem) => {
            collect_aux_types(elem, target, emit_asserts, aux_defs)?;
            let name = c_type_name(ty);
            if let std::collections::btree_map::Entry::Vacant(entry) = aux_defs.entry(name.clone())
            {
                let layout = compute_slice_layout(target);
                let elem_c = c_type_name(elem);
                let ptr_c = if elem_c == "void" {
                    "const void*".to_string()
                } else {
                    format!("const {elem_c}*")
                };
                let mut s = String::new();
                let _ = writeln!(s, "typedef struct {name} {{");
                let _ = writeln!(s, "    {ptr_c} ptr;");
                let _ = writeln!(s, "    size_t len;");
                let _ = writeln!(s, "}} {name};");
                if emit_asserts {
                    let _ = writeln!(
                        s,
                        "_Static_assert(sizeof({name}) == {}, \"Fermix ABI size mismatch for {name}\");",
                        layout.size
                    );
                    let _ = writeln!(
                        s,
                        "_Static_assert(offsetof({name}, ptr) == {}, \"Fermix ABI offset mismatch for {name}.ptr\");",
                        layout.ptr_offset
                    );
                    let _ = writeln!(
                        s,
                        "_Static_assert(offsetof({name}, len) == {}, \"Fermix ABI offset mismatch for {name}.len\");",
                        layout.len_offset
                    );
                }
                entry.insert(s);
            }
        }
        AbiType::Result { ok, err } => {
            collect_aux_types(ok, target, emit_asserts, aux_defs)?;
            collect_aux_types(err, target, emit_asserts, aux_defs)?;
            let name = c_type_name(ty);
            if let std::collections::btree_map::Entry::Vacant(entry) = aux_defs.entry(name.clone())
            {
                let layout = compute_result_layout(ok, err, target)?;
                let ok_decl = format_c_field_decl("ok", ok);
                let err_decl = format_c_field_decl("err", err);
                let mut s = String::new();
                let _ = writeln!(s, "typedef struct {name} {{");
                let _ = writeln!(s, "    uint8_t tag; /* 0 = Ok, 1 = Err */");
                let _ = writeln!(s, "    union {{");
                let _ = writeln!(s, "        {ok_decl};");
                let _ = writeln!(s, "        {err_decl};");
                let _ = writeln!(s, "    }} payload;");
                let _ = writeln!(s, "}} {name};");
                if emit_asserts {
                    let _ = writeln!(
                        s,
                        "_Static_assert(sizeof({name}) == {}, \"Fermix ABI size mismatch for {name}\");",
                        layout.size
                    );
                    let _ = writeln!(
                        s,
                        "_Static_assert(offsetof({name}, tag) == {}, \"Fermix ABI offset mismatch for {name}.tag\");",
                        layout.tag_offset
                    );
                    let _ = writeln!(
                        s,
                        "_Static_assert(offsetof({name}, payload) == {}, \"Fermix ABI offset mismatch for {name}.payload\");",
                        layout.payload_offset
                    );
                }
                entry.insert(s);
            }
        }
        AbiType::Array { elem, .. } => {
            collect_aux_types(elem, target, emit_asserts, aux_defs)?;
        }
        _ => {}
    }
    Ok(())
}

fn emit_enum(out: &mut String, layout: &EnumLayout, emit_asserts: bool, c_std: CHeaderStandard) {
    let name = &layout.name;
    if layout.size == 4 && layout.variants.iter().all(|v| v.fields.is_empty()) {
        if c_std == CHeaderStandard::C23 {
            let _ = writeln!(out, "typedef enum {name} : uint32_t {{");
        } else {
            let _ = writeln!(out, "typedef enum {name} {{");
        }
        for (idx, v) in layout.variants.iter().enumerate() {
            let comma = if idx + 1 < layout.variants.len() {
                ","
            } else {
                ""
            };
            let _ = writeln!(out, "    {name}_{} = {}{comma}", v.name, v.tag);
        }
        let _ = writeln!(out, "}} {name};");
        if emit_asserts {
            let _ = writeln!(
                out,
                "_Static_assert(sizeof({name}) == 4, \"Fermix ABI size mismatch for {name}\");"
            );
            let _ = writeln!(
                out,
                "_Static_assert(alignof({name}) == 4, \"Fermix ABI align mismatch for {name}\");"
            );
        }
        let _ = writeln!(out);
        return;
    }
    let _ = writeln!(out, "typedef struct {name} {{");
    let _ = writeln!(out, "    uint32_t tag;");
    let _ = writeln!(out, "    union {{");
    let _ = writeln!(out, "        uint8_t _fermix_unit;");
    for v in &layout.variants {
        if !v.fields.is_empty() {
            let _ = writeln!(out, "        struct {{");
            for field in &v.fields {
                let decl = format_c_field_decl(&field.name, &field.ty);
                let _ = writeln!(out, "            {decl};");
            }
            let _ = writeln!(out, "        }} v_{};", v.name);
        }
    }
    let _ = writeln!(out, "    }} payload;");
    let _ = writeln!(out, "}} {name};");

    for v in &layout.variants {
        let _ = writeln!(out, "#define {name}_{} UINT32_C({})", v.name, v.tag);
    }

    if emit_asserts {
        let _ = writeln!(
            out,
            "_Static_assert(sizeof({name}) == {}, \"Fermix ABI size mismatch for {name}\");",
            layout.size
        );
        let _ = writeln!(
            out,
            "_Static_assert(alignof({name}) == {}, \"Fermix ABI align mismatch for {name}\");",
            layout.align
        );
        let _ = writeln!(
            out,
            "_Static_assert(offsetof({name}, tag) == {}, \"Fermix ABI offset mismatch for {name}.tag\");",
            layout.tag_offset
        );
        let _ = writeln!(
            out,
            "_Static_assert(offsetof({name}, payload) == {}, \"Fermix ABI offset mismatch for {name}.payload\");",
            layout.payload_offset
        );
    }
    let _ = writeln!(out);
}

fn emit_type_with_deps(
    ty: &AbiType,
    target: &TargetAbi,
    emit_asserts: bool,
    c_std: CHeaderStandard,
    emitted: &mut std::collections::HashSet<String>,
    out: &mut String,
) -> Result<(), LayoutError> {
    match ty {
        AbiType::FrozenStruct(layout) => {
            if emitted.contains(&layout.name) {
                return Ok(());
            }
            for f in &layout.fields {
                emit_type_with_deps(&f.ty, target, emit_asserts, c_std, emitted, out)?;
            }
            if emitted.insert(layout.name.clone()) {
                emit_frozen_struct(out, layout, emit_asserts);
            }
        }
        AbiType::Enum(layout) => {
            if emitted.contains(&layout.name) {
                return Ok(());
            }
            for v in &layout.variants {
                for f in &v.fields {
                    emit_type_with_deps(&f.ty, target, emit_asserts, c_std, emitted, out)?;
                }
            }
            if emitted.insert(layout.name.clone()) {
                emit_enum(out, layout, emit_asserts, c_std);
            }
        }
        AbiType::Slice(elem) => {
            emit_type_with_deps(elem, target, emit_asserts, c_std, emitted, out)?;
            let name = c_type_name(ty);
            if emitted.insert(name.clone()) {
                let mut tmp = BTreeMap::new();
                collect_aux_types(ty, target, emit_asserts, &mut tmp)?;
                if let Some(def_src) = tmp.get(&name) {
                    out.push_str(def_src);
                    out.push('\n');
                }
            }
        }
        AbiType::Result { ok, err } => {
            emit_type_with_deps(ok, target, emit_asserts, c_std, emitted, out)?;
            emit_type_with_deps(err, target, emit_asserts, c_std, emitted, out)?;
            let name = c_type_name(ty);
            if emitted.insert(name.clone()) {
                let mut tmp = BTreeMap::new();
                collect_aux_types(ty, target, emit_asserts, &mut tmp)?;
                if let Some(def_src) = tmp.get(&name) {
                    out.push_str(def_src);
                    out.push('\n');
                }
            }
        }
        AbiType::Array { elem, .. } => {
            emit_type_with_deps(elem, target, emit_asserts, c_std, emitted, out)?;
        }
        AbiType::Primitive(_) | AbiType::Ptr | AbiType::ResilientRef { .. } => {}
    }
    Ok(())
}
