//! Fermix -> Rust safe binding generator.
//!
//! Consumes `fermix_abi::StructDef` (`frozen` and `resilient`), `TargetAbi`, and
//! Fermix exported function signatures with explicit Mutable Value Semantics (MVS)
//! parameter passing modes (`Let`, `Inout`, `Sink`), producing idiomatic, safe
//! Rust wrapper modules so callers write zero `unsafe`.

use std::collections::HashSet;
use std::fmt::{self, Write as _};

use fermix_abi::{
    AbiModule, AbiParamMode, AbiType, AbiTypeKind, AbiVersion, EnumDef, EnumLayout,
    FERMIX_VWT_MAGIC, FrozenStructLayout, LayoutError, PrimitiveType, StructDef, StructResilience,
    SymbolKey, SymbolKind, TargetAbi, ValueWitnessTable, build_value_witness_table,
    compute_enum_layout, compute_frozen_layout, mangle_symbol,
};

/// Mutable Value Semantics (MVS) parameter passing mode from Fermix v0.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MvsMode {
    /// Read-only immutable borrow (`let x: T`) -> Rust `&T`, FFI `*const T`.
    Let,
    /// Exclusive mutable in-place projection (`inout x: T`) -> Rust `&mut T`, FFI `*mut T`.
    Inout,
    /// Ownership transfer by value (`sink x: T`) -> Rust `T`, FFI `T` (by value).
    Sink,
}

impl MvsMode {
    /// Fermix source syntax keyword for this parameter mode.
    pub const fn fermix_keyword(self) -> &'static str {
        match self {
            Self::Let => "let",
            Self::Inout => "inout",
            Self::Sink => "sink",
        }
    }

    /// Canonical ABI signature fingerprint prefix for this parameter mode.
    pub const fn abi_tag(self) -> &'static str {
        match self {
            Self::Let => "let",
            Self::Inout => "inout",
            Self::Sink => "sink",
        }
    }
}

/// A single parameter in an exported Fermix function signature.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FermixParam {
    pub name: String,
    pub mode: MvsMode,
    pub ty: AbiType,
}

impl FermixParam {
    pub fn let_param(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode: MvsMode::Let,
            ty,
        }
    }

    pub fn inout_param(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode: MvsMode::Inout,
            ty,
        }
    }

    pub fn sink_param(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode: MvsMode::Sink,
            ty,
        }
    }
}

/// An exported Fermix function signature to bind in Rust.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FermixFunction {
    pub module: String,
    pub name: String,
    pub abi_version: AbiVersion,
    pub pin_minor_version: bool,
    pub params: Vec<FermixParam>,
    pub return_ty: AbiType,
    /// Optional explicit C/ELF symbol name; when `None`, mangled via `fermix_abi::mangle_symbol`.
    pub link_symbol_override: Option<String>,
    pub doc: Option<String>,
}

impl FermixFunction {
    /// Creates a new exported function using major-epoch ABI compatibility (`pin_minor_version = false`).
    pub fn new(
        module: impl Into<String>,
        name: impl Into<String>,
        abi_version: AbiVersion,
        params: Vec<FermixParam>,
        return_ty: AbiType,
    ) -> Self {
        Self {
            module: module.into(),
            name: name.into(),
            abi_version,
            pin_minor_version: false,
            params,
            return_ty,
            link_symbol_override: None,
            doc: None,
        }
    }

    /// Computes the canonical signature fingerprint including MVS modes.
    pub fn signature_fingerprint(&self) -> String {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| format!("{}:{}", p.mode.abi_tag(), p.ty.fingerprint()))
            .collect();
        format!("({})->{}", params.join(","), self.return_ty.fingerprint())
    }

    /// Returns the deterministic mangled symbol name (`fermix_v1__<module>__<name>__<hash>`),
    /// or `link_symbol_override` when explicitly specified.
    pub fn mangled_symbol(&self) -> String {
        if let Some(ref sym) = self.link_symbol_override {
            return sym.clone();
        }
        let module_path: Vec<String> = self
            .module
            .split("::")
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let key = SymbolKey {
            module_path,
            name: self.name.clone(),
            abi_version: self.abi_version,
            pin_minor_version: self.pin_minor_version,
            signature: self.signature_fingerprint(),
            kind: SymbolKind::Function,
        };
        mangle_symbol(&key)
    }
}

/// Complete specification of a Fermix exported module for Rust binding generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FermixModuleSpec {
    pub module: String,
    pub abi_version: AbiVersion,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub functions: Vec<FermixFunction>,
}

/// Configuration options for Rust binding generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustBindgenConfig {
    pub target: TargetAbi,
    /// Emit `FermixValueWitnessTable` and `FERMIX_VWT_MAGIC` even if no resilient structs are present.
    pub emit_vwt_runtime: bool,
    /// Emit compile-time `size_of`, `align_of`, and `offset_of!` assertions for frozen structs.
    pub emit_layout_assertions: bool,
    /// Optional header doc comment for the generated file.
    pub module_doc: Option<String>,
}

impl Default for RustBindgenConfig {
    fn default() -> Self {
        Self {
            target: TargetAbi::host(),
            emit_vwt_runtime: false,
            emit_layout_assertions: true,
            module_doc: None,
        }
    }
}

/// Errors produced during Rust binding generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindgenError {
    Layout(LayoutError),
    UnsupportedType { context: String, detail: String },
    DuplicateSymbol { symbol: String },
}

impl From<LayoutError> for BindgenError {
    fn from(err: LayoutError) -> Self {
        Self::Layout(err)
    }
}

impl fmt::Display for BindgenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "ABI layout error: {e}"),
            Self::UnsupportedType { context, detail } => {
                write!(f, "unsupported ABI type in `{context}`: {detail}")
            }
            Self::DuplicateSymbol { symbol } => {
                write!(f, "duplicate FFI symbol `{symbol}` in module specification")
            }
        }
    }
}

impl std::error::Error for BindgenError {}

/// Output artifact of [`generate_rust_bindings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedRustBindings {
    /// Complete Rust 2024 source code for the safe bindings module.
    pub source: String,
    /// Computed layouts for all `frozen struct` definitions.
    pub frozen_layouts: Vec<FrozenStructLayout>,
    /// Computed layouts for all `enum` definitions.
    pub enum_layouts: Vec<EnumLayout>,
    /// Computed ValueWitnessTables for all `resilient struct` definitions.
    pub value_witness_tables: Vec<ValueWitnessTable>,
    /// All foreign symbols referenced in the generated `unsafe extern "C"` block.
    pub referenced_symbols: Vec<String>,
}

/// Projects a canonical [`AbiModule`] SSOT directly into safe Rust 2024 wrapper bindings.
///
/// Uses an exhaustive `match` over [`AbiTypeKind`] (without wildcards) so any new
/// ABI type kind requires explicit Rust projection support at compile time.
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

pub fn generate_rust_bindings_from_abi_module(
    module: &AbiModule,
    config: &RustBindgenConfig,
) -> Result<GeneratedRustBindings, BindgenError> {
    let mut structs = module.structs.clone();
    for s in &mut structs {
        for f in &mut s.fields {
            normalize_compact_unit_enum_type(&mut f.ty);
        }
    }
    let mut functions = Vec::new();
    for func in &module.functions {
        if !func.is_export_c && !func.is_export_abi && !func.is_pub {
            continue;
        }
        let c_value_abi = func.is_export_c || (func.is_pub && !func.is_export_abi);
        let mut params = Vec::with_capacity(func.params.len());
        for param in &func.params {
            let mut pty = param.ty.clone();
            normalize_compact_unit_enum_type(&mut pty);
            let mode = match param.kind() {
                AbiTypeKind::Inout => MvsMode::Inout,
                AbiTypeKind::Slice => match param.mode {
                    AbiParamMode::Inout => MvsMode::Inout,
                    AbiParamMode::Let | AbiParamMode::Sink => MvsMode::Let,
                },
                AbiTypeKind::Struct => match param.mode {
                    AbiParamMode::Inout => MvsMode::Inout,
                    AbiParamMode::Sink => MvsMode::Sink,
                    AbiParamMode::Let => {
                        if matches!(pty, AbiType::ResilientRef { .. }) {
                            MvsMode::Let
                        } else if c_value_abi {
                            MvsMode::Sink
                        } else {
                            MvsMode::Let
                        }
                    }
                },
                AbiTypeKind::Prim
                | AbiTypeKind::FixedArray
                | AbiTypeKind::Enum
                | AbiTypeKind::Ptr => match param.mode {
                    AbiParamMode::Inout => MvsMode::Inout,
                    AbiParamMode::Sink => MvsMode::Sink,
                    AbiParamMode::Let => {
                        if c_value_abi {
                            MvsMode::Sink
                        } else {
                            MvsMode::Let
                        }
                    }
                },
            };
            params.push(FermixParam {
                name: param.name.clone(),
                mode,
                ty: pty,
            });
        }
        let mut ret_ty = func.ret.clone();
        normalize_compact_unit_enum_type(&mut ret_ty);
        let mut qfn =
            FermixFunction::new(&func.module, &func.name, module.abi_version, params, ret_ty);
        if c_value_abi {
            qfn.link_symbol_override = Some(func.name.clone());
        }
        qfn.doc = func.doc.clone();
        functions.push(qfn);
    }

    let spec = FermixModuleSpec {
        module: module.module_name.clone(),
        abi_version: module.abi_version,
        structs,
        enums: module.enums.clone(),
        functions,
    };
    generate_rust_bindings_impl(&spec, config, true)
}

/// Generates idiomatic, safe Rust 2024 wrapper bindings for a Fermix module.
pub fn generate_rust_bindings(
    spec: &FermixModuleSpec,
    config: &RustBindgenConfig,
) -> Result<GeneratedRustBindings, BindgenError> {
    generate_rust_bindings_impl(spec, config, false)
}

fn generate_rust_bindings_impl(
    spec: &FermixModuleSpec,
    config: &RustBindgenConfig,
    compact_unit_enums: bool,
) -> Result<GeneratedRustBindings, BindgenError> {
    let mut frozen_layouts = Vec::new();
    let mut enum_layouts = Vec::new();
    let mut value_witness_tables = Vec::new();
    let mut uses_slice = false;
    let mut uses_result = false;

    for def in &spec.structs {
        for field in &def.fields {
            scan_special_types(&field.ty, &mut uses_slice, &mut uses_result);
        }
        match def.resilience {
            StructResilience::Frozen => {
                let layout = compute_frozen_layout(def, &config.target)?;
                frozen_layouts.push(layout);
            }
            StructResilience::Resilient => {
                let vwt = build_value_witness_table(def, spec.abi_version, &config.target)?;
                value_witness_tables.push(vwt);
            }
        }
    }

    for def in &spec.enums {
        let mut elayout = compute_enum_layout(def, &config.target)?;
        if compact_unit_enums && elayout.variants.iter().all(|v| v.fields.is_empty()) {
            elayout.size = 4;
            elayout.align = 4;
            elayout.payload_size = 0;
            elayout.payload_align = 1;
        }
        for v in &elayout.variants {
            for f in &v.fields {
                scan_special_types(&f.ty, &mut uses_slice, &mut uses_result);
            }
        }
        enum_layouts.push(elayout);
    }

    for func in &spec.functions {
        for p in &func.params {
            if let AbiType::Slice(elem) = &p.ty {
                scan_special_types(elem, &mut uses_slice, &mut uses_result);
            } else {
                scan_special_types(&p.ty, &mut uses_slice, &mut uses_result);
            }
        }
        scan_special_types(&func.return_ty, &mut uses_slice, &mut uses_result);
    }

    let need_vwt = config.emit_vwt_runtime || !value_witness_tables.is_empty();

    let mut out = String::with_capacity(4096);
    if let Some(ref doc) = config.module_doc {
        for line in doc.lines() {
            let _ = writeln!(out, "//! {line}");
        }
    } else {
        let _ = writeln!(
            out,
            "//! Auto-generated safe Rust bindings for Fermix module `{}` (ABI {}).",
            spec.module, spec.abi_version
        );
        let _ = writeln!(
            out,
            "//! Target ABI: `{}` (ptr_size = {}, ptr_align = {}).",
            config.target.triple, config.target.ptr_size, config.target.ptr_align
        );
    }
    let _ = writeln!(out, "#![allow(dead_code, non_snake_case)]");
    let _ = writeln!(out);

    if uses_slice {
        emit_slice_type(&mut out);
    }
    if uses_result {
        emit_result_type(&mut out);
    }
    if need_vwt {
        emit_vwt_runtime_type(&mut out);
    }

    // 1. Emit frozen structs + compile-time layout assertions.
    for layout in &frozen_layouts {
        emit_frozen_struct(&mut out, layout, config.emit_layout_assertions)?;
    }

    // 1b. Emit enums (safe Rust enum + #[repr(C)] Raw<Name> FFI representation).
    for elayout in &enum_layouts {
        emit_enum_type(&mut out, elayout, config.emit_layout_assertions)?;
    }

    // 2. Collect all extern "C" declarations into a private `ffi` module.
    let mut seen_symbols = HashSet::new();
    let mut referenced_symbols = Vec::new();
    let mut extern_decls = String::new();

    for vwt in &value_witness_tables {
        register_symbol(&mut seen_symbols, &mut referenced_symbols, &vwt.vwt_symbol)?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}() -> *const super::FermixValueWitnessTable;",
            vwt.vwt_symbol
        );

        register_symbol(
            &mut seen_symbols,
            &mut referenced_symbols,
            &vwt.init_default_symbol,
        )?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}(dst: *mut core::ffi::c_void);",
            vwt.init_default_symbol
        );

        register_symbol(
            &mut seen_symbols,
            &mut referenced_symbols,
            &vwt.init_with_copy_symbol,
        )?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}(dst: *mut core::ffi::c_void, src: *const core::ffi::c_void);",
            vwt.init_with_copy_symbol
        );

        register_symbol(
            &mut seen_symbols,
            &mut referenced_symbols,
            &vwt.assign_with_copy_symbol,
        )?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}(dst: *mut core::ffi::c_void, src: *const core::ffi::c_void);",
            vwt.assign_with_copy_symbol
        );

        register_symbol(
            &mut seen_symbols,
            &mut referenced_symbols,
            &vwt.destroy_symbol,
        )?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}(ptr: *mut core::ffi::c_void);",
            vwt.destroy_symbol
        );

        register_symbol(
            &mut seen_symbols,
            &mut referenced_symbols,
            &vwt.init_with_take_symbol,
        )?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}(dst: *mut core::ffi::c_void, src: *mut core::ffi::c_void);",
            vwt.init_with_take_symbol
        );

        register_symbol(
            &mut seen_symbols,
            &mut referenced_symbols,
            &vwt.assign_with_take_symbol,
        )?;
        let _ = writeln!(
            extern_decls,
            "        pub(super) fn {}(dst: *mut core::ffi::c_void, src: *mut core::ffi::c_void);",
            vwt.assign_with_take_symbol
        );

        for field in &vwt.public_fields {
            let field_ty = rust_ffi_value_type(&field.ty, &format!("{}.{}", vwt.name, field.name))?;
            register_symbol(
                &mut seen_symbols,
                &mut referenced_symbols,
                &field.getter_symbol,
            )?;
            let _ = writeln!(
                extern_decls,
                "        pub(super) fn {}(self_ptr: *const core::ffi::c_void) -> {};",
                field.getter_symbol,
                qualify_for_ffi_mod(&field_ty)
            );

            register_symbol(
                &mut seen_symbols,
                &mut referenced_symbols,
                &field.setter_symbol,
            )?;
            let _ = writeln!(
                extern_decls,
                "        pub(super) fn {}(self_ptr: *mut core::ffi::c_void, value: {});",
                field.setter_symbol,
                qualify_for_ffi_mod(&field_ty)
            );
        }
    }

    for func in &spec.functions {
        let sym = func.mangled_symbol();
        register_symbol(&mut seen_symbols, &mut referenced_symbols, &sym)?;

        let mut ffi_params = Vec::with_capacity(func.params.len());
        for param in &func.params {
            if let AbiType::Slice(elem) = &param.ty {
                let elem_ty = rust_ffi_value_type(elem, &func.name)?;
                let ptr_prefix = if param.mode == MvsMode::Inout {
                    "*mut "
                } else {
                    "*const "
                };
                ffi_params.push(format!(
                    "{}_ptr: {ptr_prefix}{}",
                    param.name,
                    qualify_for_ffi_mod(&elem_ty)
                ));
                ffi_params.push(format!("{}_len: usize", param.name));
            } else {
                let ty_str = rust_ffi_param_type(param, &func.name)?;
                ffi_params.push(format!("{}: {}", param.name, qualify_for_ffi_mod(&ty_str)));
            }
        }

        let ret_str = rust_ffi_return_type(&func.return_ty, &func.name)?;
        if ret_str == "()" {
            let _ = writeln!(
                extern_decls,
                "        pub(super) fn {}({});",
                sym,
                ffi_params.join(", ")
            );
        } else {
            let _ = writeln!(
                extern_decls,
                "        pub(super) fn {}({}) -> {};",
                sym,
                ffi_params.join(", "),
                qualify_for_ffi_mod(&ret_str)
            );
        }
    }

    if !extern_decls.is_empty() {
        let _ = writeln!(out, "mod ffi {{");
        let _ = writeln!(out, "    unsafe extern \"C\" {{");
        out.push_str(&extern_decls);
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    // 3. Emit resilient struct RAII wrappers.
    for vwt in &value_witness_tables {
        emit_resilient_struct_wrapper(&mut out, vwt)?;
    }

    // 4. Emit safe Rust function wrappers with MVS parameter mapping.
    for func in &spec.functions {
        emit_safe_function_wrapper(&mut out, func)?;
    }

    Ok(GeneratedRustBindings {
        source: out,
        frozen_layouts,
        enum_layouts,
        value_witness_tables,
        referenced_symbols,
    })
}

fn register_symbol(
    seen: &mut HashSet<String>,
    ordered: &mut Vec<String>,
    symbol: &str,
) -> Result<(), BindgenError> {
    if !seen.insert(symbol.to_string()) {
        return Err(BindgenError::DuplicateSymbol {
            symbol: symbol.to_string(),
        });
    }
    ordered.push(symbol.to_string());
    Ok(())
}

fn scan_special_types(ty: &AbiType, uses_slice: &mut bool, uses_result: &mut bool) {
    match ty {
        AbiType::Slice(elem) => {
            *uses_slice = true;
            scan_special_types(elem, uses_slice, uses_result);
        }
        AbiType::Result { ok, err } => {
            *uses_result = true;
            scan_special_types(ok, uses_slice, uses_result);
            scan_special_types(err, uses_slice, uses_result);
        }
        AbiType::Array { elem, .. } => scan_special_types(elem, uses_slice, uses_result),
        AbiType::FrozenStruct(layout) => {
            for f in &layout.fields {
                scan_special_types(&f.ty, uses_slice, uses_result);
            }
        }
        AbiType::Enum(layout) => {
            for v in &layout.variants {
                for f in &v.fields {
                    scan_special_types(&f.ty, uses_slice, uses_result);
                }
            }
        }
        AbiType::Primitive(_) | AbiType::Ptr | AbiType::ResilientRef { .. } => {}
    }
}

fn emit_slice_type(out: &mut String) {
    let _ = writeln!(out, "/// ABI-stable `(ptr, len)` fat slice.");
    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Debug, Clone, Copy, PartialEq)]");
    let _ = writeln!(out, "pub struct FermixSlice<T> {{");
    let _ = writeln!(out, "    pub ptr: *const T,");
    let _ = writeln!(out, "    pub len: usize,");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
}

fn emit_result_type(out: &mut String) {
    let _ = writeln!(out, "/// ABI-stable tagged `Result<T, E>` payload.");
    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Clone, Copy)]");
    let _ = writeln!(out, "pub union FermixResultPayload<T: Copy, E: Copy> {{");
    let _ = writeln!(out, "    pub ok: T,");
    let _ = writeln!(out, "    pub err: E,");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Clone, Copy)]");
    let _ = writeln!(out, "pub struct FermixResult<T: Copy, E: Copy> {{");
    let _ = writeln!(out, "    pub tag: u8,");
    let _ = writeln!(out, "    pub payload: FermixResultPayload<T, E>,");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "impl<T: Copy, E: Copy> FermixResult<T, E> {{");
    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    pub fn into_result(self) -> Result<T, E> {{");
    let _ = writeln!(out, "        if self.tag == 0 {{");
    let _ = writeln!(out, "            Ok(unsafe {{ self.payload.ok }})");
    let _ = writeln!(out, "        }} else {{");
    let _ = writeln!(out, "            Err(unsafe {{ self.payload.err }})");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
}

fn emit_vwt_runtime_type(out: &mut String) {
    let _ = writeln!(
        out,
        "/// ASCII magic `\"FMX1\"` (`0x{FERMIX_VWT_MAGIC:08X}`) embedded in every ValueWitnessTable."
    );
    let _ = writeln!(
        out,
        "pub const FERMIX_VWT_MAGIC: u32 = 0x{FERMIX_VWT_MAGIC:08X};"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/// Runtime ValueWitnessTable exported by a Fermix dynamic library for a `resilient struct`."
    );
    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Debug, Clone, Copy)]");
    let _ = writeln!(out, "pub struct FermixValueWitnessTable {{");
    let _ = writeln!(out, "    pub magic: u32,");
    let _ = writeln!(out, "    pub abi_major: u16,");
    let _ = writeln!(out, "    pub abi_minor: u16,");
    let _ = writeln!(out, "    pub size: usize,");
    let _ = writeln!(out, "    pub stride: usize,");
    let _ = writeln!(out, "    pub align: usize,");
    let _ = writeln!(out, "    pub flags: u32,");
    let _ = writeln!(
        out,
        "    pub init_default: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void)>,"
    );
    let _ = writeln!(
        out,
        "    pub init_with_copy: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void, *const core::ffi::c_void)>,"
    );
    let _ = writeln!(
        out,
        "    pub assign_with_copy: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void, *const core::ffi::c_void)>,"
    );
    let _ = writeln!(
        out,
        "    pub destroy: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void)>,"
    );
    let _ = writeln!(
        out,
        "    pub init_with_take: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>,"
    );
    let _ = writeln!(
        out,
        "    pub assign_with_take: Option<unsafe extern \"C\" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>,"
    );
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
}

fn emit_frozen_struct(
    out: &mut String,
    layout: &FrozenStructLayout,
    emit_assertions: bool,
) -> Result<(), BindgenError> {
    let _ = writeln!(
        out,
        "/// Frozen ABI struct `{}::{}` (size = {}, align = {}).",
        layout.module, layout.name, layout.size, layout.align
    );
    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Debug, Clone, Copy, PartialEq)]");
    let _ = writeln!(out, "pub struct {} {{", layout.name);
    for field in &layout.fields {
        let ty = rust_ffi_value_type(&field.ty, &format!("{}.{}", layout.name, field.name))?;
        let _ = writeln!(out, "    pub {}: {ty},", field.name);
    }
    let _ = writeln!(out, "}}");

    if emit_assertions {
        let _ = writeln!(out, "const _: () = {{");
        let _ = writeln!(
            out,
            "    assert!(core::mem::size_of::<{}>() == {});",
            layout.name, layout.size
        );
        let _ = writeln!(
            out,
            "    assert!(core::mem::align_of::<{}>() == {});",
            layout.name, layout.align
        );
        for field in &layout.fields {
            let _ = writeln!(
                out,
                "    assert!(core::mem::offset_of!({}, {}) == {});",
                layout.name, field.name, field.offset
            );
        }
        let _ = writeln!(out, "}};");
    }
    let _ = writeln!(out);
    Ok(())
}

fn emit_resilient_struct_wrapper(
    out: &mut String,
    vwt: &ValueWitnessTable,
) -> Result<(), BindgenError> {
    let name = &vwt.name;
    let _ = writeln!(
        out,
        "/// Safe RAII wrapper for resilient struct `{}::{}`.",
        vwt.module, name
    );
    let _ = writeln!(out, "pub struct {name} {{");
    let _ = writeln!(out, "    ptr: core::ptr::NonNull<core::ffi::c_void>,");
    let _ = writeln!(out, "    vwt: *const FermixValueWitnessTable,");
    let _ = writeln!(out, "    layout: std::alloc::Layout,");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "impl {name} {{");
    let _ = writeln!(
        out,
        "    /// Allocates and default-initializes `{name}` using its runtime ValueWitnessTable."
    );
    let _ = writeln!(out, "    pub fn new() -> Self {{");
    let _ = writeln!(
        out,
        "        let vwt = unsafe {{ ffi::{}() }};",
        vwt.vwt_symbol
    );
    let _ = writeln!(
        out,
        "        assert!(!vwt.is_null(), \"Fermix VWT pointer for `{name}` is null\");"
    );
    let _ = writeln!(out, "        let vwt_ref = unsafe {{ &*vwt }};");
    let _ = writeln!(
        out,
        "        assert_eq!(vwt_ref.magic, FERMIX_VWT_MAGIC, \"Invalid Fermix VWT magic for `{name}`\");"
    );
    let _ = writeln!(
        out,
        "        let layout = std::alloc::Layout::from_size_align(vwt_ref.size, vwt_ref.align).expect(\"invalid VWT layout for `{name}`\");"
    );
    let _ = writeln!(
        out,
        "        let raw = unsafe {{ std::alloc::alloc_zeroed(layout) }};"
    );
    let _ = writeln!(
        out,
        "        let ptr = core::ptr::NonNull::new(raw.cast::<core::ffi::c_void>()).expect(\"allocation failed for `{name}`\");"
    );
    let _ = writeln!(
        out,
        "        if let Some(init_fn) = vwt_ref.init_default {{"
    );
    let _ = writeln!(out, "            unsafe {{ init_fn(ptr.as_ptr()) }};");
    let _ = writeln!(out, "        }} else {{");
    let _ = writeln!(
        out,
        "            unsafe {{ ffi::{}(ptr.as_ptr()) }};",
        vwt.init_default_symbol
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "        Self {{ ptr, vwt, layout }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    pub fn runtime_size(&self) -> usize {{");
    let _ = writeln!(out, "        unsafe {{ (*self.vwt).size }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    pub fn runtime_align(&self) -> usize {{");
    let _ = writeln!(out, "        unsafe {{ (*self.vwt).align }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    pub fn vwt_magic(&self) -> u32 {{");
    let _ = writeln!(out, "        unsafe {{ (*self.vwt).magic }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    pub fn abi_version(&self) -> (u16, u16) {{");
    let _ = writeln!(
        out,
        "        unsafe {{ ((*self.vwt).abi_major, (*self.vwt).abi_minor) }}"
    );
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    for field in &vwt.public_fields {
        let ty = rust_ffi_value_type(&field.ty, &format!("{name}.{}", field.name))?;
        let _ = writeln!(out, "    pub fn {}(&self) -> {ty} {{", field.name);
        let _ = writeln!(
            out,
            "        unsafe {{ ffi::{}(self.ptr.as_ptr()) }}",
            field.getter_symbol
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);

        let _ = writeln!(
            out,
            "    pub fn set_{}(&mut self, value: {ty}) {{",
            field.name
        );
        let _ = writeln!(
            out,
            "        unsafe {{ ffi::{}(self.ptr.as_ptr(), value) }}",
            field.setter_symbol
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(
        out,
        "    fn as_raw_ptr(&self) -> *const core::ffi::c_void {{"
    );
    let _ = writeln!(out, "        self.ptr.as_ptr()");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(
        out,
        "    fn as_raw_mut_ptr(&mut self) -> *mut core::ffi::c_void {{"
    );
    let _ = writeln!(out, "        self.ptr.as_ptr()");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "    /// Moves `src` into newly allocated storage via the P2 `init_with_take` witness without copying."
    );
    let _ = writeln!(out, "    pub fn take_from(src: Self) -> Self {{");
    let _ = writeln!(out, "        let src = core::mem::ManuallyDrop::new(src);");
    let _ = writeln!(out, "        let vwt_ref = unsafe {{ &*src.vwt }};");
    let _ = writeln!(
        out,
        "        let raw = unsafe {{ std::alloc::alloc_zeroed(src.layout) }};"
    );
    let _ = writeln!(
        out,
        "        let dst = core::ptr::NonNull::new(raw.cast::<core::ffi::c_void>()).expect(\"allocation failed taking `{name}`\");"
    );
    let _ = writeln!(
        out,
        "        if let Some(take_fn) = vwt_ref.init_with_take {{"
    );
    let _ = writeln!(
        out,
        "            unsafe {{ take_fn(dst.as_ptr(), src.ptr.as_ptr()) }};"
    );
    let _ = writeln!(out, "        }} else {{");
    let _ = writeln!(
        out,
        "            unsafe {{ ffi::{}(dst.as_ptr(), src.ptr.as_ptr()) }};",
        vwt.init_with_take_symbol
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(
        out,
        "        unsafe {{ std::alloc::dealloc(src.ptr.as_ptr().cast::<u8>(), src.layout) }};"
    );
    let _ = writeln!(
        out,
        "        Self {{ ptr: dst, vwt: src.vwt, layout: src.layout }}"
    );
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "    /// Move-assigns `src` into `self` via the P2 `assign_with_take` witness without copying."
    );
    let _ = writeln!(out, "    pub fn assign_from_take(&mut self, src: Self) {{");
    let _ = writeln!(out, "        let src = core::mem::ManuallyDrop::new(src);");
    let _ = writeln!(out, "        let vwt_ref = unsafe {{ &*self.vwt }};");
    let _ = writeln!(
        out,
        "        if let Some(assign_take_fn) = vwt_ref.assign_with_take {{"
    );
    let _ = writeln!(
        out,
        "            unsafe {{ assign_take_fn(self.ptr.as_ptr(), src.ptr.as_ptr()) }};"
    );
    let _ = writeln!(out, "        }} else {{");
    let _ = writeln!(
        out,
        "            unsafe {{ ffi::{}(self.ptr.as_ptr(), src.ptr.as_ptr()) }};",
        vwt.assign_with_take_symbol
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(
        out,
        "        unsafe {{ std::alloc::dealloc(src.ptr.as_ptr().cast::<u8>(), src.layout) }};"
    );
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(
        out,
        "    fn into_raw_for_sink(self) -> *mut core::ffi::c_void {{"
    );
    let _ = writeln!(out, "        let me = core::mem::ManuallyDrop::new(self);");
    let _ = writeln!(out, "        me.ptr.as_ptr()");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "impl Default for {name} {{");
    let _ = writeln!(out, "    fn default() -> Self {{");
    let _ = writeln!(out, "        Self::new()");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "impl Clone for {name} {{");
    let _ = writeln!(out, "    fn clone(&self) -> Self {{");
    let _ = writeln!(out, "        let vwt_ref = unsafe {{ &*self.vwt }};");
    let _ = writeln!(
        out,
        "        let raw = unsafe {{ std::alloc::alloc_zeroed(self.layout) }};"
    );
    let _ = writeln!(
        out,
        "        let dst = core::ptr::NonNull::new(raw.cast::<core::ffi::c_void>()).expect(\"allocation failed cloning `{name}`\");"
    );
    let _ = writeln!(
        out,
        "        if let Some(copy_fn) = vwt_ref.init_with_copy {{"
    );
    let _ = writeln!(
        out,
        "            unsafe {{ copy_fn(dst.as_ptr(), self.ptr.as_ptr()) }};"
    );
    let _ = writeln!(out, "        }} else {{");
    let _ = writeln!(
        out,
        "            unsafe {{ ffi::{}(dst.as_ptr(), self.ptr.as_ptr()) }};",
        vwt.init_with_copy_symbol
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(
        out,
        "        Self {{ ptr: dst, vwt: self.vwt, layout: self.layout }}"
    );
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "impl Drop for {name} {{");
    let _ = writeln!(out, "    fn drop(&mut self) {{");
    let _ = writeln!(out, "        unsafe {{");
    let _ = writeln!(out, "            let vwt_ref = &*self.vwt;");
    let _ = writeln!(
        out,
        "            if let Some(destroy_fn) = vwt_ref.destroy {{"
    );
    let _ = writeln!(out, "                destroy_fn(self.ptr.as_ptr());");
    let _ = writeln!(out, "            }} else {{");
    let _ = writeln!(
        out,
        "                ffi::{}(self.ptr.as_ptr());",
        vwt.destroy_symbol
    );
    let _ = writeln!(out, "            }}");
    let _ = writeln!(
        out,
        "            std::alloc::dealloc(self.ptr.as_ptr().cast::<u8>(), self.layout);"
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    Ok(())
}

fn emit_safe_function_wrapper(out: &mut String, func: &FermixFunction) -> Result<(), BindgenError> {
    if let Some(ref doc) = func.doc {
        for line in doc.lines() {
            let _ = writeln!(out, "/// {line}");
        }
    }
    let sym = func.mangled_symbol();

    let mut safe_params = Vec::with_capacity(func.params.len());
    let mut call_args = Vec::with_capacity(func.params.len());

    for param in &func.params {
        let safe_ty = rust_safe_param_type(param, &func.name)?;
        safe_params.push(format!("{}: {safe_ty}", param.name));
        if let AbiType::Slice(_) = &param.ty {
            if param.mode == MvsMode::Inout {
                call_args.push(format!("{}.as_mut_ptr()", param.name));
            } else {
                call_args.push(format!("{}.as_ptr()", param.name));
            }
            call_args.push(format!("{}.len()", param.name));
            continue;
        }
        let arg_expr = match (&param.ty, param.mode) {
            (AbiType::ResilientRef { .. }, MvsMode::Let) => format!("{}.as_raw_ptr()", param.name),
            (AbiType::ResilientRef { .. }, MvsMode::Inout) => {
                format!("{}.as_raw_mut_ptr()", param.name)
            }
            (AbiType::ResilientRef { .. }, MvsMode::Sink) => {
                format!("{}.into_raw_for_sink()", param.name)
            }
            (_, MvsMode::Let) => {
                let inner = rust_ffi_value_type(&param.ty, &func.name)?;
                format!("{} as *const {inner}", param.name)
            }
            (_, MvsMode::Inout) => {
                let inner = rust_ffi_value_type(&param.ty, &func.name)?;
                format!("{} as *mut {inner}", param.name)
            }
            (_, MvsMode::Sink) => param.name.clone(),
        };
        call_args.push(arg_expr);
    }

    let ret_ty = rust_ffi_return_type(&func.return_ty, &func.name)?;
    if ret_ty == "()" {
        let _ = writeln!(out, "pub fn {}({}) {{", func.name, safe_params.join(", "));
        let _ = writeln!(
            out,
            "    unsafe {{ ffi::{}({}) }};",
            sym,
            call_args.join(", ")
        );
        let _ = writeln!(out, "}}");
    } else {
        let _ = writeln!(
            out,
            "pub fn {}({}) -> {ret_ty} {{",
            func.name,
            safe_params.join(", ")
        );
        let _ = writeln!(
            out,
            "    unsafe {{ ffi::{}({}) }}",
            sym,
            call_args.join(", ")
        );
        let _ = writeln!(out, "}}");
    }
    let _ = writeln!(out);
    Ok(())
}

fn rust_primitive_type(p: PrimitiveType) -> &'static str {
    match p {
        PrimitiveType::Unit => "()",
        PrimitiveType::Bool => "bool",
        PrimitiveType::I8 => "i8",
        PrimitiveType::U8 => "u8",
        PrimitiveType::I16 => "i16",
        PrimitiveType::U16 => "u16",
        PrimitiveType::I32 => "i32",
        PrimitiveType::U32 => "u32",
        PrimitiveType::I64 => "i64",
        PrimitiveType::U64 => "u64",
        PrimitiveType::Isize => "isize",
        PrimitiveType::Usize => "usize",
        PrimitiveType::F32 => "f32",
        PrimitiveType::F64 => "f64",
    }
}

fn rust_ffi_value_type(ty: &AbiType, context: &str) -> Result<String, BindgenError> {
    match ty {
        AbiType::Primitive(p) => Ok(rust_primitive_type(*p).to_string()),
        AbiType::Ptr => Ok("*mut core::ffi::c_void".to_string()),
        AbiType::Slice(elem) => Ok(format!(
            "FermixSlice<{}>",
            rust_ffi_value_type(elem, context)?
        )),
        AbiType::Result { ok, err } => Ok(format!(
            "FermixResult<{}, {}>",
            rust_ffi_value_type(ok, context)?,
            rust_ffi_value_type(err, context)?
        )),
        AbiType::Array { elem, len } => {
            Ok(format!("[{}; {len}]", rust_ffi_value_type(elem, context)?))
        }
        AbiType::FrozenStruct(layout) => Ok(layout.name.clone()),
        AbiType::Enum(layout) => {
            if layout.size == 4 && layout.variants.iter().all(|v| v.fields.is_empty()) {
                Ok(layout.name.clone())
            } else {
                Ok(format!("Raw{}", layout.name))
            }
        }
        AbiType::ResilientRef { name, .. } => Err(BindgenError::UnsupportedType {
            context: context.to_string(),
            detail: format!("resilient struct `{name}` cannot be passed inline by value"),
        }),
    }
}

fn rust_safe_param_type(param: &FermixParam, context: &str) -> Result<String, BindgenError> {
    match (&param.ty, param.mode) {
        (AbiType::Slice(elem), MvsMode::Inout) => {
            Ok(format!("&mut [{}]", rust_ffi_value_type(elem, context)?))
        }
        (AbiType::Slice(elem), MvsMode::Let | MvsMode::Sink) => {
            Ok(format!("&[{}]", rust_ffi_value_type(elem, context)?))
        }
        (AbiType::ResilientRef { name, .. }, MvsMode::Let) => Ok(format!("&{name}")),
        (AbiType::ResilientRef { name, .. }, MvsMode::Inout) => Ok(format!("&mut {name}")),
        (AbiType::ResilientRef { name, .. }, MvsMode::Sink) => Ok(name.clone()),
        (other, MvsMode::Let) => Ok(format!("&{}", rust_ffi_value_type(other, context)?)),
        (other, MvsMode::Inout) => Ok(format!("&mut {}", rust_ffi_value_type(other, context)?)),
        (other, MvsMode::Sink) => rust_ffi_value_type(other, context),
    }
}

fn rust_ffi_param_type(param: &FermixParam, context: &str) -> Result<String, BindgenError> {
    match (&param.ty, param.mode) {
        (AbiType::ResilientRef { .. }, MvsMode::Let) => Ok("*const core::ffi::c_void".to_string()),
        (AbiType::ResilientRef { .. }, MvsMode::Inout | MvsMode::Sink) => {
            Ok("*mut core::ffi::c_void".to_string())
        }
        (other, MvsMode::Let) => Ok(format!("*const {}", rust_ffi_value_type(other, context)?)),
        (other, MvsMode::Inout) => Ok(format!("*mut {}", rust_ffi_value_type(other, context)?)),
        (other, MvsMode::Sink) => rust_ffi_value_type(other, context),
    }
}

fn rust_ffi_return_type(ty: &AbiType, context: &str) -> Result<String, BindgenError> {
    match ty {
        AbiType::ResilientRef { name, .. } => Err(BindgenError::UnsupportedType {
            context: context.to_string(),
            detail: format!("direct return of resilient struct `{name}` requires out-pointer ABI"),
        }),
        other => rust_ffi_value_type(other, context),
    }
}

/// Qualifies user-defined struct/helper names inside `mod ffi { ... }` with `super::`.
fn qualify_for_ffi_mod(ty: &str) -> String {
    if let Some(rest) = ty.strip_prefix("*const ") {
        return format!("*const {}", qualify_for_ffi_mod(rest));
    }
    if let Some(rest) = ty.strip_prefix("*mut ") {
        return format!("*mut {}", qualify_for_ffi_mod(rest));
    }
    if ty.starts_with("core::")
        || ty.starts_with("std::")
        || ty.starts_with('[')
        || ty == "()"
        || is_rust_primitive(ty)
    {
        return ty.to_string();
    }
    if let Some(inner) = ty
        .strip_prefix("FermixSlice<")
        .and_then(|s| s.strip_suffix('>'))
    {
        return format!("super::FermixSlice<{}>", qualify_for_ffi_mod(inner));
    }
    if let Some(inner) = ty
        .strip_prefix("FermixResult<")
        .and_then(|s| s.strip_suffix('>'))
        && let Some((ok, err)) = inner.split_once(", ")
    {
        return format!(
            "super::FermixResult<{}, {}>",
            qualify_for_ffi_mod(ok),
            qualify_for_ffi_mod(err)
        );
    }
    format!("super::{ty}")
}

fn is_rust_primitive(ty: &str) -> bool {
    matches!(
        ty,
        "bool"
            | "i8"
            | "u8"
            | "i16"
            | "u16"
            | "i32"
            | "u32"
            | "i64"
            | "u64"
            | "isize"
            | "usize"
            | "f32"
            | "f64"
    )
}

fn rust_safe_enum_field_type(ty: &AbiType, context: &str) -> Result<String, BindgenError> {
    match ty {
        AbiType::Enum(layout) => Ok(layout.name.clone()),
        other => rust_ffi_value_type(other, context),
    }
}

fn contains_result_type(ty: &AbiType) -> bool {
    match ty {
        AbiType::Result { .. } => true,
        AbiType::Slice(elem) | AbiType::Array { elem, .. } => contains_result_type(elem),
        AbiType::FrozenStruct(layout) => layout.fields.iter().any(|f| contains_result_type(&f.ty)),
        AbiType::Enum(layout) => layout
            .variants
            .iter()
            .any(|v| v.fields.iter().any(|f| contains_result_type(&f.ty))),
        AbiType::Primitive(_) | AbiType::Ptr | AbiType::ResilientRef { .. } => false,
    }
}

fn emit_enum_type(
    out: &mut String,
    layout: &EnumLayout,
    emit_layout_assertions: bool,
) -> Result<(), BindgenError> {
    let name = &layout.name;
    if layout.size == 4 && layout.variants.iter().all(|v| v.fields.is_empty()) {
        let _ = writeln!(
            out,
            "/// C23-ABI-compatible unit enum `{name}` (size = 4, align = 4)."
        );
        let _ = writeln!(out, "#[repr(C)]");
        let _ = writeln!(out, "#[derive(Debug, Copy, Clone, PartialEq, Eq)]");
        let _ = writeln!(out, "pub enum {name} {{");
        for v in &layout.variants {
            let _ = writeln!(out, "    {} = {},", v.name, v.tag);
        }
        let _ = writeln!(out, "}}");
        if emit_layout_assertions {
            let _ = writeln!(out, "const _: () = {{");
            let _ = writeln!(out, "    assert!(core::mem::size_of::<{name}>() == 4);");
            let _ = writeln!(out, "    assert!(core::mem::align_of::<{name}>() == 4);");
            let _ = writeln!(out, "}};");
        }
        let _ = writeln!(out);
        return Ok(());
    }
    let raw_name = format!("Raw{name}");
    let has_result_field = layout
        .variants
        .iter()
        .any(|v| v.fields.iter().any(|f| contains_result_type(&f.ty)));

    let _ = writeln!(out, "/// Safe Rust representation of Fermix enum `{name}`.");
    if has_result_field {
        let _ = writeln!(out, "#[derive(Clone, Copy)]");
    } else {
        let _ = writeln!(out, "#[derive(Debug, Clone, Copy, PartialEq)]");
    }
    let _ = writeln!(out, "pub enum {name} {{");
    for v in &layout.variants {
        if v.fields.is_empty() {
            let _ = writeln!(out, "    {},", v.name);
        } else if v.is_tuple {
            let mut tys = Vec::with_capacity(v.fields.len());
            for f in &v.fields {
                tys.push(rust_safe_enum_field_type(
                    &f.ty,
                    &format!("{name}::{}", v.name),
                )?);
            }
            let _ = writeln!(out, "    {}({}),", v.name, tys.join(", "));
        } else {
            let mut fields = Vec::with_capacity(v.fields.len());
            for f in &v.fields {
                let fty =
                    rust_safe_enum_field_type(&f.ty, &format!("{name}::{}.{}", v.name, f.name))?;
                fields.push(format!("{}: {fty}", f.name));
            }
            let _ = writeln!(out, "    {} {{ {} }},", v.name, fields.join(", "));
        }
    }
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    for v in &layout.variants {
        if !v.fields.is_empty() {
            let v_struct = format!("{raw_name}_{}", v.name);
            let _ = writeln!(out, "#[repr(C)]");
            let _ = writeln!(out, "#[derive(Clone, Copy)]");
            let _ = writeln!(out, "pub struct {v_struct} {{");
            for f in &v.fields {
                let fty = rust_ffi_value_type(&f.ty, &format!("{name}::{}.{}", v.name, f.name))?;
                let _ = writeln!(out, "    pub {}: {fty},", f.name);
            }
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
        }
    }

    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Clone, Copy)]");
    let _ = writeln!(out, "pub union {raw_name}Payload {{");
    let _ = writeln!(out, "    pub _fermix_unit: u8,");
    for v in &layout.variants {
        if !v.fields.is_empty() {
            let _ = writeln!(out, "    pub v_{}: {raw_name}_{},", v.name, v.name);
        }
    }
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "/// C23-ABI-compatible tagged representation of `{name}`."
    );
    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "#[derive(Clone, Copy)]");
    let _ = writeln!(out, "pub struct {raw_name} {{");
    let _ = writeln!(out, "    pub tag: u32,");
    let _ = writeln!(out, "    pub payload: {raw_name}Payload,");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    if emit_layout_assertions {
        let _ = writeln!(out, "const _: () = {{");
        let _ = writeln!(
            out,
            "    assert!(core::mem::size_of::<{raw_name}>() == {});",
            layout.size
        );
        let _ = writeln!(
            out,
            "    assert!(core::mem::align_of::<{raw_name}>() == {});",
            layout.align
        );
        let _ = writeln!(
            out,
            "    assert!(core::mem::offset_of!({raw_name}, tag) == {});",
            layout.tag_offset
        );
        let _ = writeln!(
            out,
            "    assert!(core::mem::offset_of!({raw_name}, payload) == {});",
            layout.payload_offset
        );
        let _ = writeln!(out, "}};");
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "impl {raw_name} {{");
    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    pub fn into_enum(self) -> {name} {{");
    let _ = writeln!(out, "        match self.tag {{");
    for v in &layout.variants {
        if v.fields.is_empty() {
            let _ = writeln!(out, "            {} => {name}::{},", v.tag, v.name);
        } else if v.is_tuple {
            let _ = writeln!(out, "            {} => {{", v.tag);
            let _ = writeln!(
                out,
                "                let v = unsafe {{ self.payload.v_{} }};",
                v.name
            );
            let args: Vec<String> = v
                .fields
                .iter()
                .map(|f| {
                    if matches!(f.ty, AbiType::Enum(_)) {
                        format!("v.{}.into_enum()", f.name)
                    } else {
                        format!("v.{}", f.name)
                    }
                })
                .collect();
            let _ = writeln!(
                out,
                "                {name}::{}({})",
                v.name,
                args.join(", ")
            );
            let _ = writeln!(out, "            }}");
        } else {
            let _ = writeln!(out, "            {} => {{", v.tag);
            let _ = writeln!(
                out,
                "                let v = unsafe {{ self.payload.v_{} }};",
                v.name
            );
            let args: Vec<String> = v
                .fields
                .iter()
                .map(|f| {
                    if matches!(f.ty, AbiType::Enum(_)) {
                        format!("{}: v.{}.into_enum()", f.name, f.name)
                    } else {
                        format!("{}: v.{}", f.name, f.name)
                    }
                })
                .collect();
            let _ = writeln!(
                out,
                "                {name}::{} {{ {} }}",
                v.name,
                args.join(", ")
            );
            let _ = writeln!(out, "            }}");
        }
    }
    let _ = writeln!(
        out,
        "            other => panic!(\"invalid {name} tag: {{other}}\"),"
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    pub fn from_enum(value: {name}) -> Self {{");
    let _ = writeln!(out, "        match value {{");
    for v in &layout.variants {
        if v.fields.is_empty() {
            let _ = writeln!(
                out,
                "            {name}::{} => Self {{ tag: {}, payload: {raw_name}Payload {{ _fermix_unit: 0 }} }},",
                v.name, v.tag
            );
        } else if v.is_tuple {
            let pat_vars: Vec<String> = v.fields.iter().map(|f| f.name.clone()).collect();
            let inits: Vec<String> = v
                .fields
                .iter()
                .map(|f| {
                    if let AbiType::Enum(inner) = &f.ty {
                        format!("{}: Raw{}::from_enum({})", f.name, inner.name, f.name)
                    } else {
                        f.name.clone()
                    }
                })
                .collect();
            let _ = writeln!(
                out,
                "            {name}::{}({}) => Self {{ tag: {}, payload: {raw_name}Payload {{ v_{}: {raw_name}_{} {{ {} }} }} }},",
                v.name,
                pat_vars.join(", "),
                v.tag,
                v.name,
                v.name,
                inits.join(", ")
            );
        } else {
            let pat_vars: Vec<String> = v.fields.iter().map(|f| f.name.clone()).collect();
            let inits: Vec<String> = v
                .fields
                .iter()
                .map(|f| {
                    if let AbiType::Enum(inner) = &f.ty {
                        format!("{}: Raw{}::from_enum({})", f.name, inner.name, f.name)
                    } else {
                        f.name.clone()
                    }
                })
                .collect();
            let _ = writeln!(
                out,
                "            {name}::{} {{ {} }} => Self {{ tag: {}, payload: {raw_name}Payload {{ v_{}: {raw_name}_{} {{ {} }} }} }},",
                v.name,
                pat_vars.join(", "),
                v.tag,
                v.name,
                v.name,
                inits.join(", ")
            );
        }
    }
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "impl From<{raw_name}> for {name} {{");
    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    fn from(raw: {raw_name}) -> Self {{");
    let _ = writeln!(out, "        raw.into_enum()");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "impl From<{name}> for {raw_name} {{");
    let _ = writeln!(out, "    #[inline]");
    let _ = writeln!(out, "    fn from(val: {name}) -> Self {{");
    let _ = writeln!(out, "        Self::from_enum(val)");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    if !has_result_field {
        let _ = writeln!(out, "impl core::fmt::Debug for {raw_name} {{");
        let _ = writeln!(
            out,
            "    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {{"
        );
        let _ = writeln!(out, "        core::fmt::Debug::fmt(&self.into_enum(), f)");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    Ok(())
}
