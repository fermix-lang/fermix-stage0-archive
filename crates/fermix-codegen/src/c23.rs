//! Strict C23 backend lowerer for Fermix M1 native code generation.
//!
//! Lowers Fermix MIR (including `(ptr, len)` slices, register-friendly `Result<T, E>`,
//! `frozen struct` layouts with compile-time `static_assert` verification,
//! `resilient struct` `ValueWitnessTable`s, exclusive `inout` `T *restrict`
//! references, structured `ForRange` vectorizable loops, `uninit` buffers,
//! and `where` trap assertions) into strict C23 and invokes the system C compiler
//! (`cc`/`gcc`) to produce real native executables and `.so` shared libraries.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use fermix_abi::{
    AbiType, AbiVersion, FrozenStructLayout, LayoutError, PrimitiveType, SymbolKey, SymbolKind,
    ValueWitnessTable, build_value_witness_table_with_destructor, compute_frozen_layout,
    compute_result_layout, compute_slice_layout, mangle_symbol,
};

use crate::backend::{
    ArtifactKind, Backend, CStandard, CodegenOptions, CodegenProfile, CompileOptions,
    CompiledArtifact, EmittedUnit,
};
use crate::mir::{
    BinOp, CallTarget, ConstValue, ExternResilientDecl, Linkage, MirFunction, MirModule, MirType,
    Operand, Rvalue, Statement, Terminator, UnaryOp,
};

/// Errors produced by [`C23Backend`].
#[derive(Debug)]
pub enum C23Error {
    Layout(LayoutError),
    Codegen(String),
    Io(std::io::Error),
    CompileFailed {
        compiler: String,
        status: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for C23Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "ABI layout error: {e}"),
            Self::Codegen(msg) => write!(f, "C23 codegen error: {msg}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::CompileFailed {
                compiler,
                status,
                stderr,
            } => write!(
                f,
                "C compiler `{compiler}` failed (exit {:?}):\n{stderr}",
                status
            ),
        }
    }
}

impl std::error::Error for C23Error {}

impl From<LayoutError> for C23Error {
    fn from(e: LayoutError) -> Self {
        Self::Layout(e)
    }
}

impl From<std::io::Error> for C23Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Zero-external-dependency, offline-reliable strict C23 backend for Fermix.
#[derive(Debug, Default, Clone, Copy)]
pub struct C23Backend;

/// Cross-platform detected C23 compiler invocation (supports `gcc`, `clang`, `cc`, and `zig cc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedCompiler {
    pub program: String,
    pub prefix_args: Vec<String>,
    pub std_flag: String,
}

impl DetectedCompiler {
    pub fn display_name(&self) -> String {
        if self.prefix_args.is_empty() {
            self.program.clone()
        } else {
            format!("{} {}", self.program, self.prefix_args.join(" "))
        }
    }
}

impl C23Backend {
    pub const fn new() -> Self {
        Self
    }

    /// Detects an available C23/C2x compiler across Linux, macOS, and Windows:
    /// `compiler_override` > `CC` > `gcc` > `clang` > `cc` > `zig cc`.
    pub fn detect_compiler_spec(
        compiler_override: Option<&str>,
    ) -> Result<DetectedCompiler, C23Error> {
        let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
        let push_spec = |raw: &str, out: &mut Vec<(String, Vec<String>)>| {
            let parts: Vec<String> = raw.split_whitespace().map(ToString::to_string).collect();
            if let Some((first, rest)) = parts.split_first() {
                out.push((first.clone(), rest.to_vec()));
            }
        };
        if let Some(c) = compiler_override
            && !c.trim().is_empty()
        {
            push_spec(c, &mut candidates);
        }
        if let Ok(cc_env) = std::env::var("CC")
            && !cc_env.trim().is_empty()
        {
            push_spec(&cc_env, &mut candidates);
        }
        candidates.push(("gcc".to_string(), Vec::new()));
        candidates.push(("clang".to_string(), Vec::new()));
        candidates.push(("cc".to_string(), Vec::new()));
        candidates.push(("zig".to_string(), vec!["cc".to_string()]));

        for (program, prefix_args) in candidates {
            for std_flag in ["-std=c23", "-std=c2x"] {
                if let Ok(mut child) = Command::new(&program)
                    .args(&prefix_args)
                    .args([std_flag, "-x", "c", "-", "-fsyntax-only"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(b"int fermix_probe(void) { return 0; }\n");
                    }
                    if let Ok(status) = child.wait()
                        && status.success()
                    {
                        return Ok(DetectedCompiler {
                            program,
                            prefix_args,
                            std_flag: std_flag.to_string(),
                        });
                    }
                }
            }
        }

        Err(C23Error::Codegen(
            "no C23/C2x-capable C compiler found (`CC`, `gcc`, `clang`, `cc`, or `zig cc`)"
                .to_string(),
        ))
    }

    /// Detects an available C compiler and returns `(compiler_display, std_flag)`.
    pub fn detect_compiler(compiler_override: Option<&str>) -> Result<(String, String), C23Error> {
        let detected = Self::detect_compiler_spec(compiler_override)?;
        Ok((detected.display_name(), detected.std_flag))
    }
}

impl Backend for C23Backend {
    type Error = C23Error;

    fn name(&self) -> &'static str {
        "c23"
    }

    fn emit_module(
        &self,
        module: &MirModule,
        options: &CodegenOptions,
    ) -> Result<EmittedUnit, Self::Error> {
        let mut ctx = LoweringCtx::new(module, options)?;
        ctx.emit_all()
    }

    fn compile_artifact(
        &self,
        unit: &EmittedUnit,
        options: &CompileOptions,
    ) -> Result<CompiledArtifact, Self::Error> {
        let detected = Self::detect_compiler_spec(options.compiler_override.as_deref())?;
        let compiler_display = detected.display_name();

        if let Some(parent) = options.output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let mut c_path = PathBuf::from(&options.output_path);
        let c_file_name = format!(
            "{}.fmx.c",
            options
                .output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("module")
        );
        c_path.set_file_name(c_file_name);
        fs::write(&c_path, &unit.source_code)?;

        let mut cmd = Command::new(&detected.program);
        cmd.args(&detected.prefix_args)
            .arg(&detected.std_flag)
            .arg("-fwrapv")
            .arg(format!("-O{}", options.opt_level.min(3)))
            .args(["-Wall", "-Wextra", "-Wpedantic", "-Werror"]);

        if options.native_cpu {
            cmd.arg("-march=native");
        }
        if options.lto {
            cmd.arg("-flto");
        }

        match options.kind {
            ArtifactKind::Executable => {}
            ArtifactKind::SharedLibrary => {
                if !cfg!(windows) {
                    cmd.arg("-fPIC");
                }
                cmd.arg("-shared");
            }
            ArtifactKind::ObjectFile => {
                if !cfg!(windows) {
                    cmd.arg("-fPIC");
                }
                cmd.arg("-c");
            }
        }

        cmd.arg(&c_path).arg("-o").arg(&options.output_path);

        for lib_dir in options
            .library_search_paths
            .iter()
            .chain(options.link_search.iter())
        {
            cmd.arg(format!("-L{}", lib_dir.display()));
        }
        if !cfg!(windows) {
            for rpath in options.rpaths.iter().chain(options.link_search.iter()) {
                cmd.arg(format!("-Wl,-rpath,{}", rpath.display()));
            }
        }
        for lib in options
            .link_libraries
            .iter()
            .chain(options.link_libs.iter())
        {
            cmd.arg(format!("-l{lib}"));
        }

        let output = cmd.output()?;
        if !output.status.success() {
            return Err(C23Error::CompileFailed {
                compiler: compiler_display,
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }

        Ok(CompiledArtifact {
            path: options.output_path.clone(),
            kind: options.kind,
            compiler_used: compiler_display,
            standard_flag: detected.std_flag,
            exported_symbols: unit.exported_symbols.clone(),
        })
    }
}

struct ExternResilientSymbols {
    vwt_symbol: String,
    fields: HashMap<String, (MirType, String, String)>, // field -> (ty, getter, setter)
}

struct LoweringCtx<'a> {
    module: &'a MirModule,
    options: &'a CodegenOptions,
    out: String,
    exported_symbols: Vec<String>,
    frozen_layouts: HashMap<String, FrozenStructLayout>,
    local_resilient_vwts: HashMap<String, ValueWitnessTable>,
    extern_resilient_syms: HashMap<String, ExternResilientSymbols>,
    local_fn_symbols: HashMap<String, String>,
    local_fn_inout_params: HashMap<String, Vec<bool>>,
    local_fn_export_c_slice_params: HashMap<String, Vec<bool>>,
    extern_fn_symbols: HashMap<(String, String), String>,
    extern_c_fn_inout_params: HashMap<String, Vec<bool>>,
    slice_types: BTreeMap<String, MirType>,
    result_types: BTreeMap<String, (MirType, MirType)>,
    loop_counter: usize,
    loop_bounds: HashMap<String, (i128, i128)>,
    slice_len_vars: HashMap<String, String>,
    slice_loop_bounds: HashMap<String, String>,
    known_slice_lens: HashMap<String, usize>,
    fn_proven_slice_min_lens: HashMap<String, usize>,
    fn_proven_slice_idx_bounds: HashMap<String, String>,
    active_slice_idx_bounds: HashMap<String, String>,
    active_slice_window_bounds: HashMap<String, (String, u128)>,
    var_add_const: HashMap<String, (String, i128)>,
}

impl<'a> LoweringCtx<'a> {
    fn new(module: &'a MirModule, options: &'a CodegenOptions) -> Result<Self, C23Error> {
        let mut frozen_layouts = HashMap::new();
        for def in &module.frozen_structs {
            let layout = compute_frozen_layout(def, &options.target)?;
            frozen_layouts.insert(def.name.clone(), layout);
        }

        let mut local_resilient_vwts = HashMap::new();
        for r in &module.resilient_structs {
            let drop_fn_name = format!("__impl_Drop_{}_drop", r.def.name);
            let has_impl_drop = module.functions.iter().any(|f| f.name == drop_fn_name);
            let has_field_drop = r
                .field_mir_types
                .iter()
                .any(|(_, fty)| mir_type_needs_drop(fty, module));
            let has_destructor = has_impl_drop || has_field_drop;
            let vwt = build_value_witness_table_with_destructor(
                &r.def,
                module.abi_version,
                &options.target,
                has_destructor,
            )?;
            local_resilient_vwts.insert(r.def.name.clone(), vwt);
        }

        let mut extern_resilient_syms = HashMap::new();
        for ext in &module.extern_resilient_structs {
            let syms = compute_extern_resilient_symbols(ext)?;
            extern_resilient_syms.insert(ext.name.clone(), syms);
        }

        let mut local_fn_symbols = HashMap::new();
        let mut local_fn_inout_params = HashMap::new();
        let mut local_fn_export_c_slice_params = HashMap::new();
        for func in &module.functions {
            let sym = if func.export_c && func.linkage != Linkage::EntryMain {
                sanitize_c_ident(&func.name)
            } else {
                match func.linkage {
                    Linkage::EntryMain => {
                        if options.test_harness {
                            "fermix_user_main".to_string()
                        } else {
                            "main".to_string()
                        }
                    }
                    Linkage::Internal => format!("fermix_local_{}", sanitize_c_ident(&func.name)),
                    Linkage::Test => format!("fermix_test_{}", sanitize_c_ident(&func.name)),
                    Linkage::Exported => {
                        let param_fps: Vec<String> = func
                            .params
                            .iter()
                            .map(|p| {
                                if p.is_inout {
                                    format!("inout<{}>", p.ty.abi_fingerprint())
                                } else {
                                    p.ty.abi_fingerprint()
                                }
                            })
                            .collect();
                        mangle_function_symbol_from_fps(
                            &module.name,
                            &func.name,
                            module.abi_version,
                            &param_fps,
                            &func.ret_ty,
                        )
                    }
                }
            };
            local_fn_symbols.insert(func.name.clone(), sym);
            local_fn_inout_params.insert(
                func.name.clone(),
                func.params.iter().map(|p| p.is_inout).collect(),
            );
            if func.export_c {
                local_fn_export_c_slice_params.insert(
                    func.name.clone(),
                    func.params
                        .iter()
                        .map(|p| matches!(p.ty, MirType::Slice(_)))
                        .collect(),
                );
            }
        }

        let mut extern_fn_symbols = HashMap::new();
        for ext_fn in &module.extern_functions {
            let param_fps: Vec<String> =
                ext_fn.params.iter().map(MirType::abi_fingerprint).collect();
            let sym = mangle_function_symbol_from_fps(
                &ext_fn.module,
                &ext_fn.name,
                ext_fn.abi_version,
                &param_fps,
                &ext_fn.ret_ty,
            );
            extern_fn_symbols.insert((ext_fn.module.clone(), ext_fn.name.clone()), sym);
        }

        let mut extern_c_fn_inout_params = HashMap::new();
        for ext_c in &module.extern_fns {
            extern_c_fn_inout_params.insert(
                ext_c.name.clone(),
                ext_c.params.iter().map(|p| p.is_inout).collect(),
            );
        }

        let mut ctx = Self {
            module,
            options,
            out: String::with_capacity(8192),
            exported_symbols: Vec::new(),
            frozen_layouts,
            local_resilient_vwts,
            extern_resilient_syms,
            local_fn_symbols,
            local_fn_inout_params,
            local_fn_export_c_slice_params,
            extern_fn_symbols,
            extern_c_fn_inout_params,
            slice_types: BTreeMap::new(),
            result_types: BTreeMap::new(),
            loop_counter: 0,
            loop_bounds: HashMap::new(),
            slice_len_vars: HashMap::new(),
            slice_loop_bounds: HashMap::new(),
            known_slice_lens: HashMap::new(),
            fn_proven_slice_min_lens: HashMap::new(),
            fn_proven_slice_idx_bounds: HashMap::new(),
            active_slice_idx_bounds: HashMap::new(),
            active_slice_window_bounds: HashMap::new(),
            var_add_const: HashMap::new(),
        };
        ctx.collect_compound_types();
        Ok(ctx)
    }

    fn collect_compound_types(&mut self) {
        for e in &self.module.enums {
            for v in &e.variants {
                for (_, pty) in &v.payload {
                    self.register_type(pty);
                }
            }
        }
        for iface in &self.module.interfaces {
            for m in &iface.methods {
                for pty in &m.params {
                    self.register_type(pty);
                }
                self.register_type(&m.ret_ty);
            }
        }
        for ext_fn in &self.module.extern_functions {
            for p in &ext_fn.params {
                self.register_type(p);
            }
            self.register_type(&ext_fn.ret_ty);
        }
        for ext_c in &self.module.extern_fns {
            for p in &ext_c.params {
                self.register_type(&p.ty);
            }
            self.register_type(&ext_c.ret_ty);
        }
        for ext_r in &self.module.extern_resilient_structs {
            for (_, ty) in &ext_r.public_fields {
                self.register_type(ty);
            }
        }
        for func in &self.module.functions {
            for p in &func.params {
                self.register_type(&p.ty);
            }
            self.register_type(&func.ret_ty);
            for l in &func.locals {
                self.register_type(&l.ty);
            }
            for bb in &func.blocks {
                for stmt in &bb.statements {
                    self.collect_stmt_types(stmt);
                }
            }
        }
    }

    fn collect_stmt_types(&mut self, stmt: &Statement) {
        match stmt {
            Statement::Assign { rvalue, .. } => match rvalue {
                Rvalue::MakeSlice { elem_ty, .. } => {
                    self.register_type(&MirType::Slice(Box::new(elem_ty.clone())));
                }
                Rvalue::MakeResultOk { ok_ty, err_ty, .. }
                | Rvalue::MakeResultErr { ok_ty, err_ty, .. }
                | Rvalue::ResultOk { ok_ty, err_ty, .. }
                | Rvalue::ResultErr { ok_ty, err_ty, .. } => {
                    self.register_type(&MirType::Result {
                        ok: Box::new(ok_ty.clone()),
                        err: Box::new(err_ty.clone()),
                    });
                }
                _ => {}
            },
            Statement::ForRange { body, .. } => {
                for inner in body {
                    self.collect_stmt_types(inner);
                }
            }
            Statement::Parallel { branches } => {
                for branch in branches {
                    for inner in branch {
                        self.collect_stmt_types(inner);
                    }
                }
            }
            _ => {}
        }
    }

    fn register_type(&mut self, ty: &MirType) {
        match ty {
            MirType::Slice(elem) => {
                self.register_type(elem);
                let name = slice_c_name(elem);
                self.slice_types
                    .entry(name)
                    .or_insert_with(|| (**elem).clone());
            }
            MirType::Result { ok, err } => {
                self.register_type(ok);
                self.register_type(err);
                let name = result_c_name(ok, err);
                self.result_types
                    .entry(name)
                    .or_insert_with(|| ((**ok).clone(), (**err).clone()));
            }
            MirType::Array { elem, .. } => self.register_type(elem),
            MirType::MutPtr(inner) => self.register_type(inner),
            _ => {}
        }
    }

    fn emit_all(&mut self) -> Result<EmittedUnit, C23Error> {
        self.emit_preamble();
        self.emit_frozen_structs_and_enums()?;
        self.emit_slices()?;
        self.emit_results()?;
        self.emit_interfaces()?;
        self.emit_extern_resilient_decls()?;
        self.emit_extern_fn_decls()?;
        self.emit_local_fn_prototypes()?;
        self.emit_local_resilient_structs()?;
        self.emit_witness_tables()?;
        self.emit_local_fn_bodies()?;
        if self.options.test_harness {
            self.emit_test_harness()?;
        }

        Ok(EmittedUnit {
            module_name: self.module.name.clone(),
            source_code: std::mem::take(&mut self.out),
            exported_symbols: std::mem::take(&mut self.exported_symbols),
        })
    }

    fn is_freestanding(&self) -> bool {
        self.options.profile == CodegenProfile::Freestanding
    }

    fn is_audit(&self) -> bool {
        self.options.profile == CodegenProfile::Audit
    }

    fn is_c89(&self) -> bool {
        self.options.c_std == CStandard::C89
    }

    fn emit_abi_asserts(&self) -> bool {
        self.options.emit_abi_assertions && self.options.c_std == CStandard::C23
    }

    fn emit_trap_stmt(&mut self, pad: &str, code_macro: &str, hosted_msg: &str) {
        if self.is_freestanding() {
            writeln!(self.out, "{pad}FMX_TRAP({code_macro});").unwrap();
        } else {
            writeln!(
                self.out,
                "{pad}FMX_TRAP_MSG({code_macro}, \"{}\");",
                escape_c_str(hosted_msg)
            )
            .unwrap();
        }
    }

    fn module_uses_arith_intrinsics(&self) -> bool {
        self.module.functions.iter().any(|f| {
            f.blocks.iter().any(|bb| {
                bb.statements.iter().any(|s| {
                    matches!(
                        s,
                        Statement::Assign {
                            rvalue: Rvalue::ArithIntrinsic { .. },
                            ..
                        }
                    )
                })
            })
        })
    }

    fn emit_arith_helpers(&mut self) {
        self.out.push_str(
            r#"
#define FMX_DEF_U_ARITH(sfx, U, UMAX) \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_wrap_add_##sfx(U a, U b) { \
    return (U)((uint64_t)a + (uint64_t)b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_wrap_sub_##sfx(U a, U b) { \
    return (U)((uint64_t)a - (uint64_t)b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_wrap_mul_##sfx(U a, U b) { \
    return (U)((uint64_t)a * (uint64_t)b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_sat_add_##sfx(U a, U b) { \
    return (a > (U)((UMAX) - b)) ? (U)(UMAX) : (U)((uint64_t)a + (uint64_t)b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_sat_sub_##sfx(U a, U b) { \
    return (a < b) ? (U)0 : (U)((uint64_t)a - (uint64_t)b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_sat_mul_##sfx(U a, U b) { \
    if (a != 0 && b > (U)((UMAX) / a)) return (U)(UMAX); \
    return (U)((uint64_t)a * (uint64_t)b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE U fmx_sat_clamp_##sfx(U x, U lo, U hi) { \
    if (lo > hi) return lo; \
    return (x < lo) ? lo : ((x > hi) ? hi : x); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_add_##sfx(U a, U b, U *out) { \
    *out = (U)((uint64_t)a + (uint64_t)b); \
    return a <= (U)((UMAX) - b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_sub_##sfx(U a, U b, U *out) { \
    *out = (U)((uint64_t)a - (uint64_t)b); \
    return a >= b; \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_mul_##sfx(U a, U b, U *out) { \
    *out = (U)((uint64_t)a * (uint64_t)b); \
    return (a == 0) || (b <= (U)((UMAX) / a)); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_div_##sfx(U a, U b, U *out) { \
    if (b == 0) { *out = (U)0; return false; } \
    *out = (U)(a / b); \
    return true; \
}

#define FMX_DEF_I_ARITH(sfx, S, U, SMIN, SMAX) \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_from_u_##sfx(U u) { \
    return (u <= (U)(SMAX)) ? (S)u : (S)((S)(u - (U)(SMAX) - (U)1) + (S)(SMIN)); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_wrap_add_##sfx(S a, S b) { \
    return fmx_from_u_##sfx((U)((uint64_t)(U)a + (uint64_t)(U)b)); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_wrap_sub_##sfx(S a, S b) { \
    return fmx_from_u_##sfx((U)((uint64_t)(U)a - (uint64_t)(U)b)); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_wrap_mul_##sfx(S a, S b) { \
    return fmx_from_u_##sfx((U)((uint64_t)(U)a * (uint64_t)(U)b)); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_sat_add_##sfx(S a, S b) { \
    if (b > 0 && a > (S)((SMAX) - b)) return (S)(SMAX); \
    if (b < 0 && a < (S)((SMIN) - b)) return (S)(SMIN); \
    return fmx_wrap_add_##sfx(a, b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_sat_sub_##sfx(S a, S b) { \
    if (b < 0 && a > (S)((SMAX) + b)) return (S)(SMAX); \
    if (b > 0 && a < (S)((SMIN) + b)) return (S)(SMIN); \
    return fmx_wrap_sub_##sfx(a, b); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_add_##sfx(S a, S b, S *out) { \
    *out = fmx_wrap_add_##sfx(a, b); \
    if (b > 0 && a > (S)((SMAX) - b)) return false; \
    if (b < 0 && a < (S)((SMIN) - b)) return false; \
    return true; \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_sub_##sfx(S a, S b, S *out) { \
    *out = fmx_wrap_sub_##sfx(a, b); \
    if (b < 0 && a > (S)((SMAX) + b)) return false; \
    if (b > 0 && a < (S)((SMIN) + b)) return false; \
    return true; \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_mul_##sfx(S a, S b, S *out) { \
    *out = fmx_wrap_mul_##sfx(a, b); \
    if (a == 0 || b == 0) return true; \
    { \
        int neg = (a < 0) != (b < 0); \
        U ua = (a < 0) ? (U)((uint64_t)0 - (uint64_t)(U)a) : (U)a; \
        U ub = (b < 0) ? (U)((uint64_t)0 - (uint64_t)(U)b) : (U)b; \
        U lim = neg ? (U)((U)(SMAX) + (U)1) : (U)(SMAX); \
        return ua <= (U)(lim / ub); \
    } \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_sat_mul_##sfx(S a, S b) { \
    S res; \
    if (fmx_checked_mul_##sfx(a, b, &res)) return res; \
    return ((a < 0) != (b < 0)) ? (S)(SMIN) : (S)(SMAX); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE S fmx_sat_clamp_##sfx(S x, S lo, S hi) { \
    if (lo > hi) return lo; \
    return (x < lo) ? lo : ((x > hi) ? hi : x); \
} \
FMX_MAYBE_UNUSED static FMX_INLINE bool fmx_checked_div_##sfx(S a, S b, S *out) { \
    if (b == 0 || (a == (S)(SMIN) && b == (S)(-1))) { *out = (S)0; return false; } \
    *out = (S)(a / b); \
    return true; \
}

FMX_DEF_U_ARITH(u8,  uint8_t,  UINT8_MAX)
FMX_DEF_U_ARITH(u16, uint16_t, UINT16_MAX)
FMX_DEF_U_ARITH(u32, uint32_t, UINT32_MAX)
FMX_DEF_U_ARITH(u64, uint64_t, UINT64_MAX)
FMX_DEF_I_ARITH(i8,  int8_t,  uint8_t,  INT8_MIN,  INT8_MAX)
FMX_DEF_I_ARITH(i16, int16_t, uint16_t, INT16_MIN, INT16_MAX)
FMX_DEF_I_ARITH(i32, int32_t, uint32_t, INT32_MIN, INT32_MAX)
FMX_DEF_I_ARITH(i64, int64_t, uint64_t, INT64_MIN, INT64_MAX)
"#,
        );
    }

    fn module_uses_bitfield_intrinsics(&self) -> bool {
        self.module.functions.iter().any(|f| {
            f.blocks.iter().any(|bb| {
                bb.statements.iter().any(|s| {
                    matches!(
                        s,
                        Statement::Assign {
                            rvalue: Rvalue::BitfieldGet { .. } | Rvalue::BitfieldSet { .. },
                            ..
                        }
                    )
                })
            })
        })
    }

    fn emit_bitfield_helpers(&mut self) {
        self.out.push_str(
            r#"
FMX_MAYBE_UNUSED static FMX_INLINE uint64_t fmx_bf_mask(uint32_t width) {
    return (width >= 64u) ? UINT64_MAX : (((uint64_t)1 << width) - (uint64_t)1);
}
FMX_MAYBE_UNUSED static FMX_INLINE uint64_t fmx_bf_get(uint64_t raw, uint32_t off, uint32_t width) {
    return (raw >> off) & fmx_bf_mask(width);
}
FMX_MAYBE_UNUSED static FMX_INLINE uint64_t fmx_bf_set(uint64_t raw, uint32_t off, uint32_t width, uint64_t val) {
    uint64_t m = fmx_bf_mask(width);
    return (raw & ~(m << off)) | ((val & m) << off);
}
"#,
        );
    }

    fn emit_preamble(&mut self) {
        let freestanding = self.is_freestanding();
        let c_std = self.options.c_std;
        self.out
            .push_str("/* Generated by Fermix M1 Strict C Backend */\n");
        if !freestanding {
            if c_std == CStandard::C23 {
                self.out.push_str("#include <assert.h>\n");
                self.out.push_str("#include <stdalign.h>\n");
            }
            self.out.push_str("#include <inttypes.h>\n");
        }
        if c_std == CStandard::C89 {
            self.out.push_str(
                "#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 199901L\n#include <stdbool.h>\n#elif !defined(__cplusplus) && !defined(bool)\ntypedef unsigned char fmx_bool;\n#define bool fmx_bool\n#define true 1\n#define false 0\n#endif\n",
            );
        } else {
            self.out.push_str("#include <stdbool.h>\n");
        }
        self.out.push_str("#include <stddef.h>\n");
        self.out.push_str("#include <stdint.h>\n");
        if !freestanding {
            self.out.push_str("#include <stdio.h>\n");
            self.out.push_str("#include <stdlib.h>\n");
            self.out.push_str("#include <string.h>\n");
        }
        self.out.push_str(
            r#"
#if defined(__GNUC__) || defined(__clang__)
#define FERMIX_EXPORT __attribute__((visibility("default")))
#else
#define FERMIX_EXPORT
#endif

#ifndef FMX_RESTRICT
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 199901L
#define FMX_RESTRICT restrict
#else
#define FMX_RESTRICT
#endif
#endif

#ifndef FMX_INLINE
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 199901L
#define FMX_INLINE inline
#elif defined(__cplusplus)
#define FMX_INLINE inline
#else
#define FMX_INLINE
#endif
#endif

#ifndef FMX_MAYBE_UNUSED
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 202311L
#define FMX_MAYBE_UNUSED [[maybe_unused]]
#elif defined(__GNUC__) || defined(__clang__)
#define FMX_MAYBE_UNUSED __attribute__((unused))
#else
#define FMX_MAYBE_UNUSED
#endif
#endif
#define FERMIX_MAYBE_UNUSED FMX_MAYBE_UNUSED

#ifndef FMX_NORETURN
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 202311L
#define FMX_NORETURN [[noreturn]]
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define FMX_NORETURN _Noreturn
#elif defined(__GNUC__) || defined(__clang__)
#define FMX_NORETURN __attribute__((noreturn))
#else
#define FMX_NORETURN
#endif
#endif
#define FERMIX_NORETURN FMX_NORETURN

#ifndef FMX_ALIGNOF
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 202311L
#define FMX_ALIGNOF(T) alignof(T)
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define FMX_ALIGNOF(T) _Alignof(T)
#else
#define FMX_ALIGNOF(T) offsetof(struct { char c; T x; }, x)
#endif
#endif

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 199901L
#if defined(__clang__)
#define FERMIX_LOOP_VECTORIZE _Pragma("clang loop vectorize(enable)")
#elif defined(__GNUC__)
#define FERMIX_LOOP_VECTORIZE _Pragma("GCC ivdep")
#else
#define FERMIX_LOOP_VECTORIZE
#endif
#else
#define FERMIX_LOOP_VECTORIZE
#endif

#ifndef FMX_LIKELY
#if defined(__has_builtin)
#if __has_builtin(__builtin_expect_with_probability)
#define FMX_LIKELY(x) __builtin_expect_with_probability(!!(x), 1, 0.9999)
#elif __has_builtin(__builtin_expect)
#define FMX_LIKELY(x) __builtin_expect(!!(x), 1)
#else
#define FMX_LIKELY(x) (x)
#endif
#elif defined(__GNUC__) && (__GNUC__ >= 9)
#define FMX_LIKELY(x) __builtin_expect_with_probability(!!(x), 1, 0.9999)
#elif defined(__GNUC__)
#define FMX_LIKELY(x) __builtin_expect(!!(x), 1)
#else
#define FMX_LIKELY(x) (x)
#endif
#endif
#ifndef FMX_UNLIKELY
#if defined(__has_builtin)
#if __has_builtin(__builtin_expect_with_probability)
#define FMX_UNLIKELY(x) __builtin_expect_with_probability(!!(x), 0, 0.9999)
#elif __has_builtin(__builtin_expect)
#define FMX_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define FMX_UNLIKELY(x) (x)
#endif
#elif defined(__GNUC__) && (__GNUC__ >= 9)
#define FMX_UNLIKELY(x) __builtin_expect_with_probability(!!(x), 0, 0.9999)
#elif defined(__GNUC__)
#define FMX_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define FMX_UNLIKELY(x) (x)
#endif
#endif

#ifndef FMX_TRAP_OOB
#define FMX_TRAP_OOB 1
#endif
#ifndef FMX_TRAP_CONTRACT
#define FMX_TRAP_CONTRACT 2
#endif
#ifndef FMX_TRAP_UNREACHABLE
#define FMX_TRAP_UNREACHABLE 3
#endif
#ifndef FMX_TRAP_AUDIT
#define FMX_TRAP_AUDIT 4
#endif
#ifndef FMX_TRAP_ARITH
#define FMX_TRAP_ARITH 5
#endif
"#,
        );

        if freestanding {
            self.out.push_str(
                r#"
#ifndef FMX_TRAP_DECLARED
#define FMX_TRAP_DECLARED
extern void fermix_trap(uint32_t trap_code);
#endif
#ifndef FMX_TRAP
#define FMX_TRAP(code) do { fermix_trap((uint32_t)(code)); for (;;) {} } while (0)
#endif
#ifndef FMX_TRAP_MSG
#define FMX_TRAP_MSG(code, msg) do { (void)(msg); FMX_TRAP(code); } while (0)
#endif
"#,
            );
        } else {
            self.out.push_str(
                r#"
FMX_MAYBE_UNUSED FERMIX_NORETURN static FMX_INLINE void fermix_trap(const char *msg) {
    fprintf(stderr, "FERMIX TRAP: %s\n", msg);
    fflush(stderr);
    abort();
}

#ifndef FMX_TRAP
#define FMX_TRAP(code) do { fprintf(stderr, "FERMIX TRAP: code %d\n", (int)(code)); fflush(stderr); abort(); } while (0)
#define FMX_TRAP_MSG(code, msg) do { (void)(code); fermix_trap(msg); } while (0)
#else
#define FMX_TRAP_MSG(code, msg) do { (void)(msg); FMX_TRAP(code); } while (0)
#endif
"#,
            );
        }

        if c_std == CStandard::C23 {
            self.out.push_str(
                r#"
#ifndef FMX_UNREACHABLE
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 202311L
#define FMX_UNREACHABLE() unreachable()
#elif defined(__GNUC__) || defined(__clang__)
#define FMX_UNREACHABLE() __builtin_unreachable()
#else
#define FMX_UNREACHABLE() FMX_TRAP(FMX_TRAP_UNREACHABLE)
#endif
#endif
"#,
            );
        } else {
            self.out.push_str(
                r#"
#ifndef FMX_UNREACHABLE
#define FMX_UNREACHABLE() FMX_TRAP(FMX_TRAP_UNREACHABLE)
#endif
"#,
            );
        }

        if self.module_uses_arith_intrinsics() {
            self.emit_arith_helpers();
        }
        if self.module_uses_bitfield_intrinsics() {
            self.emit_bitfield_helpers();
        }

        if !freestanding {
            self.out.push_str(
                r#"
typedef struct FermixValueWitnessTable {
    uint32_t magic;
    uint16_t abi_major;
    uint16_t abi_minor;
    size_t size;
    size_t stride;
    size_t align;
    uint32_t flags;
    void (*init_default)(void *dst);
    void (*init_with_copy)(void *dst, const void *src);
    void (*assign_with_copy)(void *dst, const void *src);
    void (*destroy)(void *val);
} FermixValueWitnessTable;

FMX_MAYBE_UNUSED static FMX_INLINE void *fermix_resilient_alloc(const FermixValueWitnessTable *vwt) {
    size_t align;
    size_t size;
    size_t rem;
    void *ptr;
    if (FMX_UNLIKELY(vwt == NULL || vwt->magic != 0x464D5831u)) {
        FMX_TRAP_MSG(FMX_TRAP_CONTRACT, "invalid ValueWitnessTable magic");
    }
    align = vwt->align < sizeof(void *) ? sizeof(void *) : vwt->align;
    size = vwt->size == 0 ? align : vwt->size;
    rem = size % align;
    if (rem != 0) {
        size += (align - rem);
    }
    ptr =
#if defined(_WIN32)
        _aligned_malloc(size, align);
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
        aligned_alloc(align, size);
#else
        malloc(size);
#endif
    if (FMX_UNLIKELY(ptr == NULL)) {
        FMX_TRAP_MSG(FMX_TRAP_CONTRACT, "out of memory allocating resilient value");
    }
    return ptr;
}

FMX_MAYBE_UNUSED static FMX_INLINE void fermix_resilient_free(const FermixValueWitnessTable *vwt, void *ptr) {
    if (ptr == NULL) {
        return;
    }
    if (vwt != NULL && vwt->destroy != NULL) {
        vwt->destroy(ptr);
    }
#if defined(_WIN32)
    _aligned_free(ptr);
#else
    free(ptr);
#endif
}

"#,
            );
        } else {
            self.out.push('\n');
        }
    }

    fn emit_frozen_structs_and_enums(&mut self) -> Result<(), C23Error> {
        fn abi_type_deps(ty: &AbiType, deps: &mut Vec<(bool, String)>) {
            match ty {
                AbiType::FrozenStruct(l) => deps.push((false, l.name.clone())),
                AbiType::Enum(l) => deps.push((true, l.name.clone())),
                AbiType::Array { elem, .. } | AbiType::Slice(elem) => abi_type_deps(elem, deps),
                AbiType::Result { ok, err } => {
                    abi_type_deps(ok, deps);
                    abi_type_deps(err, deps);
                }
                _ => {}
            }
        }
        fn mir_type_deps(ty: &MirType, deps: &mut Vec<(bool, String)>) {
            match ty {
                MirType::FrozenStruct(n) => deps.push((false, n.clone())),
                MirType::Enum(n) => deps.push((true, n.clone())),
                MirType::Array { elem, .. } | MirType::Slice(elem) => mir_type_deps(elem, deps),
                MirType::Result { ok, err } => {
                    mir_type_deps(ok, deps);
                    mir_type_deps(err, deps);
                }
                _ => {}
            }
        }

        let mut emitted_frozen = vec![false; self.module.frozen_structs.len()];
        let mut emitted_enums = vec![false; self.module.enums.len()];
        let mut emitted_names: HashSet<(bool, String)> = HashSet::new();

        // Iteratively emit enums and frozen structs once all of their dependencies are emitted.
        let total = self.module.frozen_structs.len() + self.module.enums.len();
        for _ in 0..=total {
            let mut progress = false;
            for idx in 0..self.module.enums.len() {
                if emitted_enums[idx] {
                    continue;
                }
                let mut deps = Vec::new();
                for v in &self.module.enums[idx].variants {
                    for (_, fty) in &v.payload {
                        mir_type_deps(fty, &mut deps);
                    }
                }
                if deps.iter().all(|d| emitted_names.contains(d)) {
                    self.emit_single_enum(idx)?;
                    emitted_enums[idx] = true;
                    emitted_names.insert((true, self.module.enums[idx].name.clone()));
                    progress = true;
                }
            }
            for idx in 0..self.module.frozen_structs.len() {
                if emitted_frozen[idx] {
                    continue;
                }
                let mut deps = Vec::new();
                for f in &self.module.frozen_structs[idx].fields {
                    abi_type_deps(&f.ty, &mut deps);
                }
                if deps.iter().all(|d| emitted_names.contains(d)) {
                    self.emit_single_frozen_struct(idx)?;
                    emitted_frozen[idx] = true;
                    emitted_names.insert((false, self.module.frozen_structs[idx].name.clone()));
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }

        // Emit any remaining items (e.g. external/unknown dependency references).
        for (idx, emitted) in emitted_enums.iter().enumerate() {
            if !emitted {
                self.emit_single_enum(idx)?;
            }
        }
        for (idx, emitted) in emitted_frozen.iter().enumerate() {
            if !emitted {
                self.emit_single_frozen_struct(idx)?;
            }
        }
        Ok(())
    }

    fn emit_single_frozen_struct(&mut self, idx: usize) -> Result<(), C23Error> {
        let def = &self.module.frozen_structs[idx];
        let layout = self
            .frozen_layouts
            .get(&def.name)
            .ok_or_else(|| C23Error::Codegen(format!("missing frozen layout {}", def.name)))?;
        let c_name = format!("fermix_frozen_{}", sanitize_c_ident(&def.name));
        writeln!(self.out, "typedef struct {c_name} {{").unwrap();
        if layout.fields.is_empty() {
            writeln!(self.out, "    uint8_t _fermix_empty;").unwrap();
        } else {
            for field in &layout.fields {
                let decl = abi_type_to_c_decl(&field.ty, &sanitize_c_ident(&field.name))?;
                writeln!(self.out, "    {decl};").unwrap();
            }
        }
        writeln!(self.out, "}} {c_name};").unwrap();

        if self.emit_abi_asserts() {
            writeln!(
                self.out,
                "static_assert(sizeof({c_name}) == {}, \"frozen struct {} size mismatch\");",
                layout.c_storage_size(),
                def.name
            )
            .unwrap();
            writeln!(
                self.out,
                "static_assert(alignof({c_name}) == {}, \"frozen struct {} align mismatch\");",
                layout.align, def.name
            )
            .unwrap();
            for field in &layout.fields {
                writeln!(
                    self.out,
                    "static_assert(offsetof({c_name}, {}) == {}, \"frozen struct {}.{} offset mismatch\");",
                    sanitize_c_ident(&field.name),
                    field.offset,
                    def.name,
                    field.name
                )
                .unwrap();
            }
        }
        self.out.push('\n');
        Ok(())
    }

    fn emit_single_enum(&mut self, idx: usize) -> Result<(), C23Error> {
        let def = &self.module.enums[idx];
        let c_name = format!("fermix_enum_{}", sanitize_c_ident(&def.name));
        writeln!(self.out, "typedef struct {c_name} {{").unwrap();
        writeln!(self.out, "    uint32_t tag;").unwrap();
        writeln!(self.out, "    union {{").unwrap();
        writeln!(self.out, "        uint8_t _fermix_unit;").unwrap();
        for variant in &def.variants {
            if !variant.payload.is_empty() {
                let v_ident = format!("v_{}", sanitize_c_ident(&variant.name));
                writeln!(self.out, "        struct {{").unwrap();
                for (fname, fty) in &variant.payload {
                    let decl = mir_var_decl(fty, &sanitize_c_ident(fname))?;
                    writeln!(self.out, "            {decl};").unwrap();
                }
                writeln!(self.out, "        }} {v_ident};").unwrap();
            }
        }
        writeln!(self.out, "    }} payload;").unwrap();
        writeln!(self.out, "}} {c_name};\n").unwrap();
        Ok(())
    }

    fn emit_interfaces(&mut self) -> Result<(), C23Error> {
        for iface in &self.module.interfaces {
            let iface_id = sanitize_c_ident(&iface.name);
            let vt_name = format!("fermix_vtable_{iface_id}");
            let dyn_name = format!("fermix_dyn_{iface_id}");
            writeln!(self.out, "typedef struct {vt_name} {{").unwrap();
            if iface.methods.is_empty() {
                writeln!(self.out, "    uint8_t _fermix_empty;").unwrap();
            } else {
                for m in &iface.methods {
                    let ret_c = mir_type_to_c(&m.ret_ty)?;
                    let m_id = sanitize_c_ident(&m.name);
                    let mut param_parts = vec!["void *self".to_string()];
                    for (i, pty) in m.params.iter().enumerate() {
                        param_parts.push(format!("{} p{i}", mir_type_to_c(pty)?));
                    }
                    writeln!(
                        self.out,
                        "    {ret_c} (*{m_id})({});",
                        param_parts.join(", ")
                    )
                    .unwrap();
                }
            }
            writeln!(self.out, "}} {vt_name};").unwrap();
            writeln!(self.out, "typedef struct {dyn_name} {{").unwrap();
            writeln!(self.out, "    void *data;").unwrap();
            writeln!(self.out, "    const {vt_name} *vtable;").unwrap();
            writeln!(self.out, "}} {dyn_name};\n").unwrap();
        }
        Ok(())
    }

    fn emit_witness_tables(&mut self) -> Result<(), C23Error> {
        for wt in &self.module.witness_tables {
            let iface_id = sanitize_c_ident(&wt.interface_name);
            let conc_id = sanitize_c_ident(&wt.concrete_type);
            let vt_name = format!("fermix_vtable_{iface_id}");
            let wt_sym = format!("fermix_witness_{iface_id}__{conc_id}");
            writeln!(
                self.out,
                "FERMIX_MAYBE_UNUSED static const {vt_name} {wt_sym} = {{"
            )
            .unwrap();
            if wt.method_impls.is_empty() {
                writeln!(self.out, "    ._fermix_empty = 0u,").unwrap();
            } else {
                for (m_name, fn_name) in &wt.method_impls {
                    let fn_sym = self.local_fn_symbols.get(fn_name).ok_or_else(|| {
                        C23Error::Codegen(format!(
                            "witness table `{} for {}` references unknown function `{fn_name}`",
                            wt.interface_name, wt.concrete_type
                        ))
                    })?;
                    writeln!(self.out, "    .{} = {fn_sym},", sanitize_c_ident(m_name)).unwrap();
                }
            }
            writeln!(self.out, "}};\n").unwrap();
        }
        Ok(())
    }

    fn emit_test_harness(&mut self) -> Result<(), C23Error> {
        let test_fns: Vec<&MirFunction> = self
            .module
            .functions
            .iter()
            .filter(|f| f.is_test() || self.module.test_functions.contains(&f.name))
            .collect();

        writeln!(self.out, "int main(void) {{").unwrap();
        writeln!(self.out, "    size_t _fermix_passed = 0;").unwrap();
        writeln!(self.out, "    size_t _fermix_failed = 0;").unwrap();
        for func in &test_fns {
            let sym = &self.local_fn_symbols[&func.name];
            let esc = escape_c_str(&func.name);
            match func.ret_ty {
                MirType::Bool => {
                    writeln!(self.out, "    if ({sym}()) {{").unwrap();
                    writeln!(self.out, "        printf(\"[PASS] {esc}\\n\");").unwrap();
                    writeln!(self.out, "        _fermix_passed += 1;").unwrap();
                    writeln!(self.out, "    }} else {{").unwrap();
                    writeln!(self.out, "        printf(\"[FAIL] {esc}\\n\");").unwrap();
                    writeln!(self.out, "        _fermix_failed += 1;").unwrap();
                    writeln!(self.out, "    }}").unwrap();
                }
                MirType::Unit => {
                    writeln!(self.out, "    {sym}();").unwrap();
                    writeln!(self.out, "    printf(\"[PASS] {esc}\\n\");").unwrap();
                    writeln!(self.out, "    _fermix_passed += 1;").unwrap();
                }
                _ => {
                    writeln!(self.out, "    if ({sym}() == 0) {{").unwrap();
                    writeln!(self.out, "        printf(\"[PASS] {esc}\\n\");").unwrap();
                    writeln!(self.out, "        _fermix_passed += 1;").unwrap();
                    writeln!(self.out, "    }} else {{").unwrap();
                    writeln!(self.out, "        printf(\"[FAIL] {esc}\\n\");").unwrap();
                    writeln!(self.out, "        _fermix_failed += 1;").unwrap();
                    writeln!(self.out, "    }}").unwrap();
                }
            }
        }
        writeln!(
            self.out,
            "    printf(\"test result: %zu/%zu passed, %zu failed\\n\", _fermix_passed, _fermix_passed + _fermix_failed, _fermix_failed);"
        )
        .unwrap();
        writeln!(self.out, "    return _fermix_failed == 0 ? 0 : 1;").unwrap();
        writeln!(self.out, "}}\n").unwrap();
        Ok(())
    }

    fn emit_slices(&mut self) -> Result<(), C23Error> {
        let slice_abi = compute_slice_layout(&self.options.target);
        for (c_name, elem_ty) in &self.slice_types {
            let elem_c = mir_type_to_c(elem_ty)?;
            writeln!(self.out, "typedef struct {c_name} {{").unwrap();
            writeln!(self.out, "    {elem_c} *ptr;").unwrap();
            writeln!(self.out, "    size_t len;").unwrap();
            writeln!(self.out, "}} {c_name};").unwrap();
            if self.emit_abi_asserts() {
                writeln!(
                    self.out,
                    "static_assert(sizeof({c_name}) == {}, \"slice ABI size mismatch\");",
                    slice_abi.size
                )
                .unwrap();
                writeln!(
                    self.out,
                    "static_assert(offsetof({c_name}, ptr) == {}, \"slice ptr offset mismatch\");",
                    slice_abi.ptr_offset
                )
                .unwrap();
                writeln!(
                    self.out,
                    "static_assert(offsetof({c_name}, len) == {}, \"slice len offset mismatch\");",
                    slice_abi.len_offset
                )
                .unwrap();
            }
            self.out.push('\n');
        }
        Ok(())
    }

    fn emit_results(&mut self) -> Result<(), C23Error> {
        for (c_name, (ok_ty, err_ty)) in &self.result_types {
            let ok_c = mir_type_to_c(ok_ty)?;
            let err_c = mir_type_to_c(err_ty)?;
            writeln!(self.out, "typedef struct {c_name} {{").unwrap();
            writeln!(self.out, "    uint8_t tag;").unwrap();
            writeln!(self.out, "    union {{").unwrap();
            if *ok_ty == MirType::Unit {
                writeln!(self.out, "        uint8_t ok;").unwrap();
            } else {
                writeln!(self.out, "        {ok_c} ok;").unwrap();
            }
            if *err_ty == MirType::Unit {
                writeln!(self.out, "        uint8_t err;").unwrap();
            } else {
                writeln!(self.out, "        {err_c} err;").unwrap();
            }
            writeln!(self.out, "    }} payload;").unwrap();
            writeln!(self.out, "}} {c_name};").unwrap();

            if self.options.emit_abi_assertions
                && let (Some(ok_abi), Some(err_abi)) = (ok_ty.to_abi_type(), err_ty.to_abi_type())
            {
                let res_abi = compute_result_layout(&ok_abi, &err_abi, &self.options.target)?;
                if *ok_ty != MirType::Unit && *err_ty != MirType::Unit {
                    writeln!(
                        self.out,
                        "static_assert(sizeof({c_name}) == {}, \"Result ABI size mismatch\");",
                        res_abi.size
                    )
                    .unwrap();
                    writeln!(
                        self.out,
                        "static_assert(alignof({c_name}) == {}, \"Result ABI align mismatch\");",
                        res_abi.align
                    )
                    .unwrap();
                    writeln!(
                        self.out,
                        "static_assert(offsetof({c_name}, payload) == {}, \"Result payload offset mismatch\");",
                        res_abi.payload_offset
                    )
                    .unwrap();
                    if res_abi.is_register_friendly {
                        writeln!(
                            self.out,
                            "static_assert(sizeof({c_name}) <= {}, \"Result must fit in two registers\");",
                            self.options.target.two_register_return_limit
                        )
                        .unwrap();
                    }
                }
            }
            self.out.push('\n');
        }
        Ok(())
    }

    fn emit_local_resilient_structs(&mut self) -> Result<(), C23Error> {
        for r in &self.module.resilient_structs {
            if let Some(vwt) = self.local_resilient_vwts.get(&r.def.name) {
                writeln!(
                    self.out,
                    "FERMIX_EXPORT const FermixValueWitnessTable *{}(void);",
                    vwt.vwt_symbol
                )
                .unwrap();
            }
        }
        for r in &self.module.resilient_structs {
            let vwt = self
                .local_resilient_vwts
                .get(&r.def.name)
                .ok_or_else(|| C23Error::Codegen(format!("missing VWT for {}", r.def.name)))?
                .clone();
            let c_impl = format!("fermix_resilient_impl_{}", sanitize_c_ident(&r.def.name));

            // 1. Concrete private struct definition (hidden inside the .so)
            writeln!(self.out, "typedef struct {c_impl} {{").unwrap();
            if vwt.concrete_layout.fields.is_empty() {
                writeln!(self.out, "    uint8_t _fermix_empty;").unwrap();
            } else {
                for field in &vwt.concrete_layout.fields {
                    let decl = abi_type_to_c_decl(&field.ty, &sanitize_c_ident(&field.name))?;
                    writeln!(self.out, "    {decl};").unwrap();
                }
            }
            writeln!(self.out, "}} {c_impl};").unwrap();

            if self.emit_abi_asserts() {
                writeln!(
                    self.out,
                    "static_assert(sizeof({c_impl}) == {}, \"resilient concrete size mismatch\");",
                    vwt.size
                )
                .unwrap();
                writeln!(
                    self.out,
                    "static_assert(alignof({c_impl}) == {}, \"resilient concrete align mismatch\");",
                    vwt.align
                )
                .unwrap();
                for field in &vwt.concrete_layout.fields {
                    writeln!(
                        self.out,
                        "static_assert(offsetof({c_impl}, {}) == {}, \"resilient field offset mismatch\");",
                        sanitize_c_ident(&field.name),
                        field.offset
                    )
                    .unwrap();
                }
            }

            // 2. Witness lifecycle functions
            writeln!(
                self.out,
                "FERMIX_EXPORT void {}(void *dst) {{",
                vwt.init_default_symbol
            )
            .unwrap();
            writeln!(self.out, "    memset(dst, 0, sizeof({c_impl}));").unwrap();
            if !r.default_inits.is_empty() {
                writeln!(self.out, "    {c_impl} *self = ({c_impl} *)dst;").unwrap();
                for (field_name, const_val) in &r.default_inits {
                    writeln!(
                        self.out,
                        "    self->{} = {};",
                        sanitize_c_ident(field_name),
                        emit_const(const_val)
                    )
                    .unwrap();
                }
            }
            writeln!(self.out, "}}").unwrap();
            self.exported_symbols.push(vwt.init_default_symbol.clone());

            writeln!(
                self.out,
                "FERMIX_EXPORT void {}(void *dst, const void *src) {{",
                vwt.init_with_copy_symbol
            )
            .unwrap();
            writeln!(self.out, "    memcpy(dst, src, sizeof({c_impl}));").unwrap();
            writeln!(self.out, "}}").unwrap();
            self.exported_symbols
                .push(vwt.init_with_copy_symbol.clone());

            writeln!(
                self.out,
                "FERMIX_EXPORT void {}(void *dst, const void *src) {{",
                vwt.assign_with_copy_symbol
            )
            .unwrap();
            writeln!(self.out, "    memmove(dst, src, sizeof({c_impl}));").unwrap();
            writeln!(self.out, "}}").unwrap();
            self.exported_symbols
                .push(vwt.assign_with_copy_symbol.clone());

            let drop_fn_name = format!("__impl_Drop_{}_drop", r.def.name);
            let drop_sym = self.local_fn_symbols.get(&drop_fn_name).cloned();
            let has_field_drop = r
                .field_mir_types
                .iter()
                .any(|(_, fty)| mir_type_needs_drop(fty, self.module));
            writeln!(
                self.out,
                "FERMIX_EXPORT void {}(void *val) {{",
                vwt.destroy_symbol
            )
            .unwrap();
            writeln!(self.out, "    if (val == NULL) {{ return; }}").unwrap();
            if let Some(ref sym) = drop_sym {
                writeln!(self.out, "    {sym}(val);").unwrap();
            }
            if has_field_drop {
                writeln!(self.out, "    {c_impl} *self = ({c_impl} *)val;").unwrap();
                let mut depth = 0usize;
                for (fname, fty) in r.field_mir_types.iter().rev() {
                    if mir_type_needs_drop(fty, self.module) {
                        let fexpr = format!("self->{}", sanitize_c_ident(fname));
                        self.emit_resilient_field_drop(&fexpr, fty, &mut depth)?;
                    }
                }
            }
            writeln!(self.out, "    memset(val, 0, sizeof({c_impl}));").unwrap();
            writeln!(self.out, "}}").unwrap();
            self.exported_symbols.push(vwt.destroy_symbol.clone());

            // 3. Static ValueWitnessTable instance and exported accessor
            let vwt_static_name = format!("fermix_vwt_data_{}", sanitize_c_ident(&r.def.name));
            writeln!(
                self.out,
                "static const FermixValueWitnessTable {vwt_static_name} = {{"
            )
            .unwrap();
            writeln!(self.out, "    .magic = 0x{:08x}u,", vwt.magic).unwrap();
            writeln!(self.out, "    .abi_major = {}u,", vwt.abi_version.major).unwrap();
            writeln!(self.out, "    .abi_minor = {}u,", vwt.abi_version.minor).unwrap();
            writeln!(self.out, "    .size = sizeof({c_impl}),").unwrap();
            writeln!(self.out, "    .stride = {}u,", vwt.stride).unwrap();
            writeln!(self.out, "    .align = alignof({c_impl}),").unwrap();
            writeln!(self.out, "    .flags = {}u,", vwt.flags.0).unwrap();
            writeln!(self.out, "    .init_default = {},", vwt.init_default_symbol).unwrap();
            writeln!(
                self.out,
                "    .init_with_copy = {},",
                vwt.init_with_copy_symbol
            )
            .unwrap();
            writeln!(
                self.out,
                "    .assign_with_copy = {},",
                vwt.assign_with_copy_symbol
            )
            .unwrap();
            writeln!(self.out, "    .destroy = {},", vwt.destroy_symbol).unwrap();
            writeln!(self.out, "}};").unwrap();

            writeln!(
                self.out,
                "FERMIX_EXPORT const FermixValueWitnessTable *{}(void) {{ return &{vwt_static_name}; }}",
                vwt.vwt_symbol
            )
            .unwrap();
            self.exported_symbols.push(vwt.vwt_symbol.clone());

            // 4. Exported public field getters & setters
            for pf in &vwt.public_fields {
                let c_ty = abi_type_to_c_type(&pf.ty)?;
                let c_field = sanitize_c_ident(&pf.name);
                writeln!(
                    self.out,
                    "FERMIX_EXPORT {c_ty} {}(const void *self) {{ return ((const {c_impl} *)self)->{c_field}; }}",
                    pf.getter_symbol
                )
                .unwrap();
                writeln!(
                    self.out,
                    "FERMIX_EXPORT void {}(void *self, {c_ty} value) {{ (({c_impl} *)self)->{c_field} = value; }}",
                    pf.setter_symbol
                )
                .unwrap();
                self.exported_symbols.push(pf.getter_symbol.clone());
                self.exported_symbols.push(pf.setter_symbol.clone());
            }
            self.out.push('\n');
        }
        Ok(())
    }

    fn emit_resilient_field_drop(
        &mut self,
        expr: &str,
        ty: &MirType,
        depth: &mut usize,
    ) -> Result<(), C23Error> {
        match ty {
            MirType::FrozenStruct(sname) => {
                let drop_fn = format!("__impl_Drop_{sname}_drop");
                if let Some(func) = self.module.functions.iter().find(|f| f.name == drop_fn) {
                    let sym = &self.local_fn_symbols[&drop_fn];
                    let is_inout = func.params.first().is_some_and(|p| p.is_inout);
                    if is_inout {
                        writeln!(self.out, "    {sym}(&({expr}));").unwrap();
                    } else {
                        writeln!(self.out, "    {sym}({expr});").unwrap();
                    }
                } else if let Some(sdef) =
                    self.module.frozen_structs.iter().find(|s| s.name == *sname)
                {
                    let mut visited = HashSet::new();
                    for f in sdef.fields.iter().rev() {
                        if abi_type_needs_drop(&f.ty, self.module, &mut visited) {
                            let fexpr = format!("{expr}.{}", sanitize_c_ident(&f.name));
                            self.emit_abi_field_drop(&fexpr, &f.ty, depth)?;
                        }
                    }
                }
            }
            MirType::Enum(ename) => {
                let drop_fn = format!("__impl_Drop_{ename}_drop");
                if let Some(func) = self.module.functions.iter().find(|f| f.name == drop_fn) {
                    let sym = &self.local_fn_symbols[&drop_fn];
                    let is_inout = func.params.first().is_some_and(|p| p.is_inout);
                    if is_inout {
                        writeln!(self.out, "    {sym}(&({expr}));").unwrap();
                    } else {
                        writeln!(self.out, "    {sym}({expr});").unwrap();
                    }
                }
            }
            MirType::ResilientHandle(rname) => {
                let vwt_fn = self.lookup_vwt_symbol(rname)?;
                writeln!(self.out, "    fermix_resilient_free({vwt_fn}(), {expr});").unwrap();
            }
            MirType::Array { elem, len } if mir_type_needs_drop(elem, self.module) && *len > 0 => {
                let idx_var = format!("_di_{}", *depth);
                *depth += 1;
                writeln!(
                    self.out,
                    "    for (size_t {idx_var} = {len}; {idx_var} > 0; --{idx_var}) {{"
                )
                .unwrap();
                let elem_expr = format!("({expr})[{idx_var} - 1]");
                self.emit_resilient_field_drop(&elem_expr, elem, depth)?;
                writeln!(self.out, "    }}").unwrap();
            }
            _ => {}
        }
        Ok(())
    }

    fn emit_abi_field_drop(
        &mut self,
        expr: &str,
        ty: &AbiType,
        depth: &mut usize,
    ) -> Result<(), C23Error> {
        match ty {
            AbiType::FrozenStruct(sdef) => {
                let drop_fn = format!("__impl_Drop_{}_drop", sdef.name);
                if let Some(func) = self.module.functions.iter().find(|f| f.name == drop_fn) {
                    let sym = &self.local_fn_symbols[&drop_fn];
                    let is_inout = func.params.first().is_some_and(|p| p.is_inout);
                    if is_inout {
                        writeln!(self.out, "    {sym}(&({expr}));").unwrap();
                    } else {
                        writeln!(self.out, "    {sym}({expr});").unwrap();
                    }
                } else {
                    let mut visited = HashSet::new();
                    for f in sdef.fields.iter().rev() {
                        if abi_type_needs_drop(&f.ty, self.module, &mut visited) {
                            let fexpr = format!("{expr}.{}", sanitize_c_ident(&f.name));
                            self.emit_abi_field_drop(&fexpr, &f.ty, depth)?;
                        }
                    }
                }
            }
            AbiType::Enum(edef) => {
                let drop_fn = format!("__impl_Drop_{}_drop", edef.name);
                if let Some(func) = self.module.functions.iter().find(|f| f.name == drop_fn) {
                    let sym = &self.local_fn_symbols[&drop_fn];
                    let is_inout = func.params.first().is_some_and(|p| p.is_inout);
                    if is_inout {
                        writeln!(self.out, "    {sym}(&({expr}));").unwrap();
                    } else {
                        writeln!(self.out, "    {sym}({expr});").unwrap();
                    }
                }
            }
            AbiType::ResilientRef { name, .. } => {
                let vwt_fn = self.lookup_vwt_symbol(name)?;
                writeln!(self.out, "    fermix_resilient_free({vwt_fn}(), {expr});").unwrap();
            }
            AbiType::Array { elem, len } => {
                let mut visited = HashSet::new();
                if abi_type_needs_drop(elem, self.module, &mut visited) && *len > 0 {
                    let idx_var = format!("_di_{}", *depth);
                    *depth += 1;
                    writeln!(
                        self.out,
                        "    for (size_t {idx_var} = {len}; {idx_var} > 0; --{idx_var}) {{"
                    )
                    .unwrap();
                    let elem_expr = format!("({expr})[{idx_var} - 1]");
                    self.emit_abi_field_drop(&elem_expr, elem, depth)?;
                    writeln!(self.out, "    }}").unwrap();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn emit_extern_resilient_decls(&mut self) -> Result<(), C23Error> {
        for ext in &self.module.extern_resilient_structs {
            let syms = &self.extern_resilient_syms[&ext.name];
            writeln!(
                self.out,
                "extern const FermixValueWitnessTable *{}(void);",
                syms.vwt_symbol
            )
            .unwrap();
            for (field_name, field_ty) in &ext.public_fields {
                let (_, getter, setter) = &syms.fields[field_name];
                let c_ty = mir_type_to_c(field_ty)?;
                writeln!(self.out, "extern {c_ty} {getter}(const void *self);").unwrap();
                writeln!(self.out, "extern void {setter}(void *self, {c_ty} value);").unwrap();
            }
            self.out.push('\n');
        }
        Ok(())
    }

    fn emit_extern_fn_decls(&mut self) -> Result<(), C23Error> {
        for ext_fn in &self.module.extern_functions {
            let sym = &self.extern_fn_symbols[&(ext_fn.module.clone(), ext_fn.name.clone())];
            let ret_c = mir_type_to_c(&ext_fn.ret_ty)?;
            let params_c = if ext_fn.params.is_empty() {
                "void".to_string()
            } else {
                let mut parts = Vec::with_capacity(ext_fn.params.len());
                for (i, p) in ext_fn.params.iter().enumerate() {
                    parts.push(format!("{} p{i}", mir_type_to_c(p)?));
                }
                parts.join(", ")
            };
            writeln!(self.out, "extern {ret_c} {sym}({params_c});").unwrap();
        }
        for ext_c in &self.module.extern_fns {
            if is_c_stdlib_header_fn(&ext_c.name) {
                continue;
            }
            let sym = sanitize_c_ident(&ext_c.name);
            let ret_c = mir_type_to_c(&ext_c.ret_ty)?;
            let params_c = if ext_c.params.is_empty() {
                "void".to_string()
            } else {
                let mut parts = Vec::with_capacity(ext_c.params.len());
                for p in &ext_c.params {
                    let c_name = sanitize_c_ident(&p.name);
                    if p.is_inout {
                        parts.push(mir_inout_param_decl(&p.ty, &c_name)?);
                    } else {
                        parts.push(mir_var_decl(&p.ty, &c_name)?);
                    }
                }
                parts.join(", ")
            };
            writeln!(self.out, "extern {ret_c} {sym}({params_c});").unwrap();
        }
        if !self.module.extern_functions.is_empty() || !self.module.extern_fns.is_empty() {
            self.out.push('\n');
        }
        Ok(())
    }

    fn emit_local_fn_prototypes(&mut self) -> Result<(), C23Error> {
        for func in &self.module.functions {
            if func.linkage == Linkage::EntryMain && !self.options.test_harness {
                continue;
            }
            let sig = self.format_fn_signature(func)?;
            writeln!(self.out, "{sig};").unwrap();
        }
        if !self.module.functions.is_empty() {
            self.out.push('\n');
        }
        Ok(())
    }

    fn emit_local_fn_bodies(&mut self) -> Result<(), C23Error> {
        for func in &self.module.functions {
            let sig = self.format_fn_signature(func)?;
            if func.linkage == Linkage::Exported || func.export_c {
                self.exported_symbols
                    .push(self.local_fn_symbols[&func.name].clone());
            }
            writeln!(self.out, "{sig} {{").unwrap();
            if func.export_c {
                for p in &func.params {
                    if let MirType::Slice(elem) = &p.ty {
                        let c_name = sanitize_c_ident(&p.name);
                        let slice_ty = slice_c_name(elem);
                        let elem_c = mir_type_to_c(elem)?;
                        if self.is_c89() {
                            if p.is_inout {
                                writeln!(self.out, "    {slice_ty} __fmx_slice_{c_name};").unwrap();
                                writeln!(
                                    self.out,
                                    "    {slice_ty} * FMX_RESTRICT {c_name} = &__fmx_slice_{c_name};"
                                )
                                .unwrap();
                            } else {
                                writeln!(self.out, "    {slice_ty} {c_name};").unwrap();
                            }
                        } else if p.is_inout {
                            writeln!(
                                self.out,
                                "    {slice_ty} __fmx_slice_{c_name} = {{ .ptr = {c_name}_ptr, .len = {c_name}_len }};"
                            )
                            .unwrap();
                            writeln!(
                                self.out,
                                "    {slice_ty} * FMX_RESTRICT {c_name} = &__fmx_slice_{c_name};"
                            )
                            .unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "    {slice_ty} {c_name} = {{ .ptr = ({elem_c} *){c_name}_ptr, .len = {c_name}_len }};"
                            )
                            .unwrap();
                        }
                    }
                }
            }

            // Identify single-use `ResultIsOk` temporaries feeding directly into a
            // `Terminator::Branch` so we fuse `FMX_LIKELY((res).tag == 0u)` at the
            // branch site and elide the detached `bool` temporary, plus identify
            // cold error-return blocks (`fail` / `trap`) for `FMX_UNLIKELY` hints.
            let local_mentions = count_local_mentions(func);
            let mut fused_result_branches: HashMap<usize, &Operand> = HashMap::new();
            let mut elided_locals: HashSet<&str> = HashSet::new();
            let mut cold_err_blocks: HashSet<&str> = HashSet::new();
            for (bb_idx, bb) in func.blocks.iter().enumerate() {
                if is_cold_err_block(bb) {
                    cold_err_blocks.insert(bb.label.as_str());
                }
                if let (
                    Some(Statement::Assign {
                        dst,
                        rvalue: Rvalue::ResultIsOk(res_op),
                    }),
                    Terminator::Branch {
                        cond: Operand::Local(cond_name),
                        ..
                    },
                ) = (bb.statements.last(), &bb.terminator)
                    && dst == cond_name
                    && !func.params.iter().any(|p| p.name == *dst)
                    && local_mentions.get(dst.as_str()).copied().unwrap_or(0) == 2
                {
                    fused_result_branches.insert(bb_idx, res_op);
                    elided_locals.insert(dst.as_str());
                }
            }

            // Declare locals (64-byte aligned heap allocation when `heap_aligned: true`,
            // or stack allocation omitting blind `= {0}` zero-init when `uninit: true`)
            let mut heap_locals: Vec<&str> = Vec::new();
            for local in &func.locals {
                if elided_locals.contains(local.name.as_str()) {
                    continue;
                }
                let c_name = sanitize_c_ident(&local.name);
                if local.heap_aligned {
                    heap_locals.push(local.name.as_str());
                    let ptr_decl = mir_heap_ptr_decl(&local.ty, &c_name)?;
                    let ptr_cast = mir_heap_ptr_cast(&local.ty)?;
                    let sizeof_ty = mir_sizeof_type(&local.ty)?;
                    writeln!(
                        self.out,
                        "    {ptr_decl} = ({ptr_cast})aligned_alloc(64, ((sizeof({sizeof_ty}) + 63) / 64) * 64);"
                    )
                    .unwrap();
                    writeln!(
                        self.out,
                        "    if ({c_name} == NULL) {{ fermix_trap(\"out of memory in 64-byte aligned heap allocation\"); }}"
                    )
                    .unwrap();
                    if !local.uninit {
                        writeln!(self.out, "    memset({c_name}, 0, sizeof({sizeof_ty}));")
                            .unwrap();
                    }
                } else {
                    let decl = mir_var_decl(&local.ty, &c_name)?;
                    let attr = if local.name.starts_with('_') {
                        "FMX_MAYBE_UNUSED "
                    } else {
                        ""
                    };
                    if local.uninit {
                        writeln!(self.out, "    {attr}{decl};").unwrap();
                    } else {
                        writeln!(self.out, "    {attr}{decl} = {{0}};").unwrap();
                    }
                }
            }
            if func.export_c && self.is_c89() {
                for p in &func.params {
                    if let MirType::Slice(elem) = &p.ty {
                        let c_name = sanitize_c_ident(&p.name);
                        let elem_c = mir_type_to_c(elem)?;
                        if p.is_inout {
                            writeln!(self.out, "    __fmx_slice_{c_name}.ptr = {c_name}_ptr;")
                                .unwrap();
                            writeln!(self.out, "    __fmx_slice_{c_name}.len = {c_name}_len;")
                                .unwrap();
                        } else {
                            writeln!(self.out, "    {c_name}.ptr = ({elem_c} *){c_name}_ptr;")
                                .unwrap();
                            writeln!(self.out, "    {c_name}.len = {c_name}_len;").unwrap();
                        }
                    }
                }
            }
            if self.is_audit() && func.export_c {
                for p in &func.params {
                    let c_name = sanitize_c_ident(&p.name);
                    match &p.ty {
                        MirType::Slice(_) => {
                            let msg = format!(
                                "audit: null slice pointer for `{}` in `{}`",
                                p.name, func.name
                            );
                            writeln!(
                                self.out,
                                "    if (FMX_UNLIKELY(({c_name}_len) > 0 && !({c_name}_ptr))) {{ FMX_TRAP_MSG(FMX_TRAP_AUDIT, \"{}\"); }}",
                                escape_c_str(&msg)
                            )
                            .unwrap();
                        }
                        MirType::Ptr | MirType::MutPtr(_) => {
                            let msg =
                                format!("audit: null pointer for `{}` in `{}`", p.name, func.name);
                            writeln!(
                                self.out,
                                "    if (FMX_UNLIKELY(!({c_name}))) {{ FMX_TRAP_MSG(FMX_TRAP_AUDIT, \"{}\"); }}",
                                escape_c_str(&msg)
                            )
                            .unwrap();
                        }
                        MirType::Enum(enum_name) => {
                            if p.is_inout {
                                let msg = format!(
                                    "audit: null inout pointer for `{}` in `{}`",
                                    p.name, func.name
                                );
                                writeln!(
                                    self.out,
                                    "    if (FMX_UNLIKELY(!({c_name}))) {{ FMX_TRAP_MSG(FMX_TRAP_AUDIT, \"{}\"); }}",
                                    escape_c_str(&msg)
                                )
                                .unwrap();
                            }
                            if let Some(edef) =
                                self.module.enums.iter().find(|e| e.name == *enum_name)
                            {
                                let n = edef.variants.len();
                                let tag_expr = if p.is_inout {
                                    format!("({c_name}->tag)")
                                } else {
                                    format!("({c_name}.tag)")
                                };
                                let msg = format!(
                                    "audit: invalid enum discriminant for `{}` in `{}`",
                                    p.name, func.name
                                );
                                writeln!(
                                    self.out,
                                    "    if (FMX_UNLIKELY((uint64_t)({tag_expr}) >= (uint64_t){n}U)) {{ FMX_TRAP_MSG(FMX_TRAP_AUDIT, \"{}\"); }}",
                                    escape_c_str(&msg)
                                )
                                .unwrap();
                            }
                        }
                        _ if p.is_inout => {
                            let msg = format!(
                                "audit: null inout pointer for `{}` in `{}`",
                                p.name, func.name
                            );
                            writeln!(
                                self.out,
                                "    if (FMX_UNLIKELY(!({c_name}))) {{ FMX_TRAP_MSG(FMX_TRAP_AUDIT, \"{}\"); }}",
                                escape_c_str(&msg)
                            )
                            .unwrap();
                        }
                        _ => {}
                    }
                }
            }
            if func.linkage == Linkage::EntryMain && !self.options.test_harness {
                writeln!(self.out, "    (void)argc;").unwrap();
                writeln!(self.out, "    (void)argv;").unwrap();
                let uses_os_args = self
                    .module
                    .extern_fns
                    .iter()
                    .any(|e| e.name == "fermix_os_argc" || e.name == "fermix_os_argv")
                    || self
                        .module
                        .extern_functions
                        .iter()
                        .any(|e| e.name == "fermix_os_argc" || e.name == "fermix_os_argv");
                if uses_os_args {
                    writeln!(
                        self.out,
                        "    extern void fermix_os_init_args(int argc, char **argv);"
                    )
                    .unwrap();
                    writeln!(self.out, "    fermix_os_init_args(argc, argv);").unwrap();
                }
            }

            // Build local/param type lookup and track pointer-backed variables
            // (`inout` parameters and `heap_aligned` locals).
            let mut var_types: HashMap<String, MirType> = HashMap::new();
            let mut ptr_vars: HashSet<&str> = HashSet::new();
            for p in &func.params {
                var_types.insert(p.name.clone(), p.ty.clone());
                if p.is_inout {
                    ptr_vars.insert(p.name.as_str());
                }
            }
            for l in &func.locals {
                var_types.insert(l.name.clone(), l.ty.clone());
                if l.heap_aligned {
                    ptr_vars.insert(l.name.as_str());
                }
            }

            let mut referenced_labels = HashSet::new();
            for bb in &func.blocks {
                match &bb.terminator {
                    Terminator::Goto(lbl) => {
                        referenced_labels.insert(lbl.as_str());
                    }
                    Terminator::Branch {
                        then_bb, else_bb, ..
                    } => {
                        referenced_labels.insert(then_bb.as_str());
                        referenced_labels.insert(else_bb.as_str());
                    }
                    Terminator::SwitchTag {
                        cases, default_bb, ..
                    } => {
                        for (_, target_bb) in cases {
                            referenced_labels.insert(target_bb.as_str());
                        }
                        referenced_labels.insert(default_bb.as_str());
                    }
                    Terminator::SwitchInt {
                        cases, default_bb, ..
                    } => {
                        for (_, target_bb) in cases {
                            referenced_labels.insert(target_bb.as_str());
                        }
                        referenced_labels.insert(default_bb.as_str());
                    }
                    Terminator::Return(_) | Terminator::Trap(_) => {}
                }
            }

            let (block_slice_bounds, block_window_bounds) =
                collect_branch_slice_bounds(func, &var_types);
            self.loop_bounds.clear();
            self.slice_loop_bounds.clear();
            self.fn_proven_slice_min_lens.clear();
            self.fn_proven_slice_idx_bounds.clear();
            for (bb_idx, bb) in func.blocks.iter().enumerate() {
                self.slice_len_vars.clear();
                self.known_slice_lens.clear();
                self.var_add_const.clear();
                self.active_slice_idx_bounds = self.fn_proven_slice_idx_bounds.clone();
                self.active_slice_window_bounds.clear();
                if let Some(entries) = block_slice_bounds.get(bb.label.as_str()) {
                    for (idx_var, slice_var) in entries {
                        self.active_slice_idx_bounds
                            .insert(idx_var.clone(), slice_var.clone());
                    }
                }
                if let Some(w_entries) = block_window_bounds.get(bb.label.as_str()) {
                    for (base_var, slice_var, window_n) in w_entries {
                        self.active_slice_window_bounds
                            .insert(base_var.clone(), (slice_var.clone(), *window_n));
                    }
                }
                if referenced_labels.contains(bb.label.as_str()) {
                    writeln!(self.out, "bb_{}:", sanitize_c_ident(&bb.label)).unwrap();
                }
                let fused_result_op = fused_result_branches.get(&bb_idx).copied();
                let stmts = if fused_result_op.is_some() {
                    &bb.statements[..bb.statements.len() - 1]
                } else {
                    bb.statements.as_slice()
                };
                for stmt in stmts {
                    self.emit_statement(stmt, &mut var_types, &ptr_vars, 1)?;
                }
                self.emit_terminator(
                    &bb.terminator,
                    func,
                    &ptr_vars,
                    &heap_locals,
                    fused_result_op,
                    &cold_err_blocks,
                )?;
            }

            writeln!(self.out, "}}\n").unwrap();
        }
        Ok(())
    }

    fn format_fn_signature(&self, func: &MirFunction) -> Result<String, C23Error> {
        if func.linkage == Linkage::EntryMain {
            if self.options.test_harness {
                return Ok("FERMIX_MAYBE_UNUSED static int fermix_user_main(void)".to_string());
            }
            return Ok("int main(int argc, char **argv)".to_string());
        }
        let sym = &self.local_fn_symbols[&func.name];
        let ret_c = mir_type_to_c(&func.ret_ty)?;
        let qualifier = if func.export_c {
            "FERMIX_EXPORT "
        } else {
            match func.linkage {
                Linkage::Internal => "FERMIX_MAYBE_UNUSED static ",
                Linkage::Test => "FERMIX_MAYBE_UNUSED static ",
                Linkage::Exported => "FERMIX_EXPORT ",
                Linkage::EntryMain => "",
            }
        };
        let params_c = if func.params.is_empty() {
            "void".to_string()
        } else {
            let mut parts = Vec::with_capacity(func.params.len());
            for p in &func.params {
                let c_name = sanitize_c_ident(&p.name);
                if func.export_c
                    && let MirType::Slice(elem) = &p.ty
                {
                    let elem_c = mir_type_to_c(elem)?;
                    if p.is_inout {
                        parts.push(format!(
                            "{elem_c} * FMX_RESTRICT {c_name}_ptr, size_t {c_name}_len"
                        ));
                    } else {
                        parts.push(format!(
                            "const {elem_c} * FMX_RESTRICT {c_name}_ptr, size_t {c_name}_len"
                        ));
                    }
                } else if p.is_inout {
                    parts.push(mir_inout_param_decl(&p.ty, &c_name)?);
                } else {
                    parts.push(mir_var_decl(&p.ty, &c_name)?);
                }
            }
            parts.join(", ")
        };
        Ok(format!("{qualifier}{ret_c} {sym}({params_c})"))
    }

    fn emit_call_args(
        &self,
        target: &CallTarget,
        args: &[Operand],
        inout_params: &HashSet<&str>,
    ) -> Result<String, C23Error> {
        let callee_inout: Option<&[bool]> = match target {
            CallTarget::Local(name) => self.local_fn_inout_params.get(name).map(Vec::as_slice),
            CallTarget::Extern { .. } => None,
            CallTarget::ExternC(name) => self.extern_c_fn_inout_params.get(name).map(Vec::as_slice),
        };
        let callee_export_c_slice: Option<&[bool]> = match target {
            CallTarget::Local(name) => self
                .local_fn_export_c_slice_params
                .get(name)
                .map(Vec::as_slice),
            _ => None,
        };
        let mut parts = Vec::with_capacity(args.len());
        for (idx, arg) in args.iter().enumerate() {
            let is_export_c_slice = callee_export_c_slice
                .and_then(|flags| flags.get(idx).copied())
                .unwrap_or(false);
            if is_export_c_slice {
                let expr = emit_operand(arg, inout_params);
                parts.push(format!("({expr}).ptr, ({expr}).len"));
                continue;
            }
            let expects_inout = callee_inout
                .and_then(|flags| flags.get(idx).copied())
                .unwrap_or(false);
            if expects_inout {
                match arg {
                    Operand::Local(local_name) => {
                        let c_name = sanitize_c_ident(local_name);
                        if inout_params.contains(local_name.as_str()) {
                            // Forwarding an `inout` pointer directly preserves `T *restrict`.
                            parts.push(c_name);
                        } else {
                            parts.push(format!("&{c_name}"));
                        }
                    }
                    Operand::Const(_) => {
                        return Err(C23Error::Codegen(format!(
                            "cannot pass constant literal to inout parameter #{idx} of {target:?}"
                        )));
                    }
                }
            } else {
                parts.push(emit_operand(arg, inout_params));
            }
        }
        Ok(parts.join(", "))
    }

    fn emit_statement(
        &mut self,
        stmt: &Statement,
        var_types: &mut HashMap<String, MirType>,
        inout_params: &HashSet<&str>,
        indent: usize,
    ) -> Result<(), C23Error> {
        let pad = "    ".repeat(indent);
        match stmt {
            Statement::Assign { dst, rvalue } => {
                self.invalidate_slice_tracking(dst);
                let dst_c = sanitize_c_ident(dst);
                let dst_lval = if inout_params.contains(dst.as_str()) {
                    format!("(*{dst_c})")
                } else {
                    dst_c
                };
                match rvalue {
                    Rvalue::Use(op) => {
                        if let Some(MirType::Array { len, .. }) = var_types.get(dst) {
                            if self.is_freestanding() {
                                let src_expr = emit_operand(op, inout_params);
                                writeln!(
                                    self.out,
                                    "{pad}{{ size_t _fmx_ci; for (_fmx_ci = 0; _fmx_ci < (size_t){len}u; _fmx_ci++) {{ ({dst_lval})[_fmx_ci] = ({src_expr})[_fmx_ci]; }} }}"
                                )
                                .unwrap();
                            } else {
                                writeln!(
                                    self.out,
                                    "{pad}memcpy({dst_lval}, {}, sizeof({dst_lval}));",
                                    emit_operand(op, inout_params)
                                )
                                .unwrap();
                            }
                        } else {
                            if let Operand::Local(src_name) = op {
                                if let Some((b, off)) = self.var_add_const.get(src_name).cloned() {
                                    self.var_add_const.insert(dst.clone(), (b, off));
                                } else {
                                    self.var_add_const
                                        .insert(dst.clone(), (src_name.clone(), 0));
                                }
                            }
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = {};",
                                emit_operand(op, inout_params)
                            )
                            .unwrap();
                        }
                    }
                    Rvalue::Binary { op, lhs, rhs } => {
                        if *op == BinOp::Add {
                            if let (Operand::Local(base), Some(k)) = (lhs, const_int_value(rhs)) {
                                if let Some((rb, roff)) = self.var_add_const.get(base).cloned() {
                                    self.var_add_const.insert(dst.clone(), (rb, roff + k));
                                } else {
                                    self.var_add_const.insert(dst.clone(), (base.clone(), k));
                                }
                            } else if let (Some(k), Operand::Local(base)) =
                                (const_int_value(lhs), rhs)
                            {
                                if let Some((rb, roff)) = self.var_add_const.get(base).cloned() {
                                    self.var_add_const.insert(dst.clone(), (rb, roff + k));
                                } else {
                                    self.var_add_const.insert(dst.clone(), (base.clone(), k));
                                }
                            }
                        }
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({} {} {});",
                            emit_operand(lhs, inout_params),
                            binop_to_c(*op),
                            emit_operand(rhs, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::Unary { op, operand } => {
                        let prefix = match op {
                            UnaryOp::Neg => "-",
                            UnaryOp::Not => "!",
                        };
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({prefix}{});",
                            emit_operand(operand, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::Cast { val, target_ty } => {
                        if let Operand::Local(src_name) = val {
                            if let Some((b, off)) = self.var_add_const.get(src_name).cloned() {
                                self.var_add_const.insert(dst.clone(), (b, off));
                            } else {
                                self.var_add_const
                                    .insert(dst.clone(), (src_name.clone(), 0));
                            }
                        }
                        let c_ty = mir_type_to_c(target_ty)?;
                        let val_c = emit_operand(val, inout_params);
                        let src_ty = operand_mir_type(val, var_types);
                        let dst_is_ptr = is_ptr_mir_type(target_ty);
                        let src_is_ptr = src_ty.as_ref().is_some_and(is_ptr_mir_type);
                        let dst_is_int = is_int_mir_type(target_ty);
                        let src_is_int = src_ty.as_ref().is_some_and(is_int_mir_type);
                        if (dst_is_ptr && src_is_int) || (dst_is_int && src_is_ptr) {
                            writeln!(self.out, "{pad}{dst_lval} = ({c_ty})(uintptr_t)({val_c});")
                                .unwrap();
                        } else {
                            writeln!(self.out, "{pad}{dst_lval} = ({c_ty})({val_c});").unwrap();
                        }
                    }
                    Rvalue::MakeSlice {
                        array_local,
                        elem_ty,
                        len,
                    } => {
                        let slice_ty = slice_c_name(elem_ty);
                        let arr_expr = if inout_params.contains(array_local.as_str()) {
                            format!("(*{})", sanitize_c_ident(array_local))
                        } else {
                            sanitize_c_ident(array_local)
                        };
                        let len_expr = emit_operand(len, inout_params);
                        if self.is_c89() {
                            writeln!(self.out, "{pad}({dst_lval}).ptr = {arr_expr};").unwrap();
                            writeln!(self.out, "{pad}({dst_lval}).len = (size_t)({len_expr});")
                                .unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = ({slice_ty}){{ .ptr = {arr_expr}, .len = (size_t)({len_expr}) }};"
                            )
                            .unwrap();
                        }
                        if let Some(n) = const_int_value(len)
                            && n >= 0
                        {
                            self.known_slice_lens.insert(dst.clone(), n as usize);
                        }
                    }
                    Rvalue::SliceLen(slice_op) => {
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({}).len;",
                            emit_operand(slice_op, inout_params)
                        )
                        .unwrap();
                        if let Operand::Local(slice_name) = slice_op {
                            self.slice_len_vars.insert(dst.clone(), slice_name.clone());
                        }
                    }
                    Rvalue::SliceIndex { slice, index } => {
                        let slice_expr = emit_operand(slice, inout_params);
                        let idx_expr = emit_operand(index, inout_params);
                        self.emit_slice_bounds_check(&pad, &slice_expr, slice, &idx_expr, index);
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({slice_expr}).ptr[(size_t)({idx_expr})];"
                        )
                        .unwrap();
                    }
                    Rvalue::ArrayGet { array, index } => {
                        let idx_expr = emit_operand(index, inout_params);
                        match array {
                            Operand::Local(name) => {
                                if let Some(MirType::Array { len, .. }) = var_types.get(name) {
                                    self.emit_array_bounds_check(&pad, &idx_expr, index, *len);
                                }
                                let arr_c = sanitize_c_ident(name);
                                if inout_params.contains(name.as_str()) {
                                    writeln!(
                                        self.out,
                                        "{pad}{dst_lval} = (*{arr_c})[(size_t)({idx_expr})];"
                                    )
                                    .unwrap();
                                } else {
                                    writeln!(
                                        self.out,
                                        "{pad}{dst_lval} = {arr_c}[(size_t)({idx_expr})];"
                                    )
                                    .unwrap();
                                }
                            }
                            other => {
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = ({})[(size_t)({idx_expr})];",
                                    emit_operand(other, inout_params)
                                )
                                .unwrap();
                            }
                        }
                    }
                    Rvalue::MakeResultOk {
                        ok_ty,
                        err_ty,
                        value,
                    }
                    | Rvalue::ResultOk {
                        ok_ty,
                        err_ty,
                        value,
                    } => {
                        let res_ty = result_c_name(ok_ty, err_ty);
                        let val_c = if *ok_ty == MirType::Unit {
                            "0u".to_string()
                        } else {
                            emit_operand(value, inout_params)
                        };
                        if self.is_c89() {
                            writeln!(self.out, "{pad}({dst_lval}).tag = 0u;").unwrap();
                            writeln!(self.out, "{pad}({dst_lval}).payload.ok = {val_c};").unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = ({res_ty}){{ .tag = 0u, .payload = {{ .ok = {val_c} }} }};"
                            )
                            .unwrap();
                        }
                    }
                    Rvalue::MakeResultErr {
                        ok_ty,
                        err_ty,
                        value,
                    }
                    | Rvalue::ResultErr {
                        ok_ty,
                        err_ty,
                        value,
                    } => {
                        let res_ty = result_c_name(ok_ty, err_ty);
                        let val_c = if *err_ty == MirType::Unit {
                            "0u".to_string()
                        } else {
                            emit_operand(value, inout_params)
                        };
                        if self.is_c89() {
                            writeln!(self.out, "{pad}({dst_lval}).tag = 1u;").unwrap();
                            writeln!(self.out, "{pad}({dst_lval}).payload.err = {val_c};").unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = ({res_ty}){{ .tag = 1u, .payload = {{ .err = {val_c} }} }};"
                            )
                            .unwrap();
                        }
                    }
                    Rvalue::ResultIsOk(res_op) => {
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = (({}).tag == 0u);",
                            emit_operand(res_op, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::ResultUnwrapOk(res_op) => {
                        let expr = emit_operand(res_op, inout_params);
                        if self.is_freestanding() {
                            writeln!(
                                self.out,
                                "{pad}if (FMX_UNLIKELY(({expr}).tag != 0u)) {{ FMX_TRAP(FMX_TRAP_CONTRACT); }}"
                            )
                            .unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "{pad}if (FMX_UNLIKELY(({expr}).tag != 0u)) {{ FMX_TRAP_MSG(FMX_TRAP_CONTRACT, \"called unwrap_ok on Err Result\"); }}"
                            )
                            .unwrap();
                        }
                        writeln!(self.out, "{pad}{dst_lval} = ({expr}).payload.ok;").unwrap();
                    }
                    Rvalue::ResultUnwrapErr(res_op) => {
                        let expr = emit_operand(res_op, inout_params);
                        if self.is_freestanding() {
                            writeln!(
                                self.out,
                                "{pad}if (FMX_UNLIKELY(({expr}).tag != 1u)) {{ FMX_TRAP(FMX_TRAP_CONTRACT); }}"
                            )
                            .unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "{pad}if (FMX_UNLIKELY(({expr}).tag != 1u)) {{ FMX_TRAP_MSG(FMX_TRAP_CONTRACT, \"called unwrap_err on Ok Result\"); }}"
                            )
                            .unwrap();
                        }
                        writeln!(self.out, "{pad}{dst_lval} = ({expr}).payload.err;").unwrap();
                    }
                    Rvalue::FrozenStructInit {
                        struct_name,
                        fields,
                    } => {
                        let c_struct = format!("fermix_frozen_{}", sanitize_c_ident(struct_name));
                        let mut scalar_inits = Vec::new();
                        let mut array_copies = Vec::new();
                        for (f, op) in fields {
                            if let Operand::Local(src_name) = op
                                && matches!(var_types.get(src_name), Some(MirType::Array { .. }))
                            {
                                array_copies.push((f, op));
                            } else {
                                scalar_inits.push(format!(
                                    ".{} = {}",
                                    sanitize_c_ident(f),
                                    emit_operand(op, inout_params)
                                ));
                            }
                        }
                        if self.is_c89() {
                            for (f, op) in fields {
                                let fc = sanitize_c_ident(f);
                                if let Operand::Local(src_name) = op
                                    && let Some(MirType::Array { len, .. }) =
                                        var_types.get(src_name)
                                {
                                    let src_expr = emit_operand(op, inout_params);
                                    writeln!(
                                        self.out,
                                        "{pad}{{ size_t _fmx_ci; for (_fmx_ci = 0; _fmx_ci < (size_t){len}u; _fmx_ci++) {{ ({dst_lval}).{fc}[_fmx_ci] = ({src_expr})[_fmx_ci]; }} }}"
                                    )
                                    .unwrap();
                                } else {
                                    writeln!(
                                        self.out,
                                        "{pad}({dst_lval}).{fc} = {};",
                                        emit_operand(op, inout_params)
                                    )
                                    .unwrap();
                                }
                            }
                        } else {
                            let inits = if scalar_inits.is_empty() {
                                "0".to_string()
                            } else {
                                scalar_inits.join(", ")
                            };
                            writeln!(self.out, "{pad}{dst_lval} = ({c_struct}){{ {inits} }};")
                                .unwrap();
                            for (f, op) in array_copies {
                                let fc = sanitize_c_ident(f);
                                if self.is_freestanding() {
                                    let len = if let Operand::Local(src_name) = op
                                        && let Some(MirType::Array { len, .. }) =
                                            var_types.get(src_name)
                                    {
                                        *len
                                    } else {
                                        0
                                    };
                                    let src_expr = emit_operand(op, inout_params);
                                    writeln!(
                                        self.out,
                                        "{pad}{{ size_t _fmx_ci; for (_fmx_ci = 0; _fmx_ci < (size_t){len}u; _fmx_ci++) {{ ({dst_lval}).{fc}[_fmx_ci] = ({src_expr})[_fmx_ci]; }} }}"
                                    )
                                    .unwrap();
                                } else {
                                    writeln!(
                                        self.out,
                                        "{pad}memcpy(({dst_lval}).{fc}, {}, sizeof(({dst_lval}).{fc}));",
                                        emit_operand(op, inout_params)
                                    )
                                    .unwrap();
                                }
                            }
                        }
                    }
                    Rvalue::FrozenFieldGet { target, field } => {
                        let field_c = sanitize_c_ident(field);
                        match target {
                            Operand::Local(name) if inout_params.contains(name.as_str()) => {
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = {}->{field_c};",
                                    sanitize_c_ident(name)
                                )
                                .unwrap();
                            }
                            _ => {
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = ({}).{field_c};",
                                    emit_operand(target, inout_params)
                                )
                                .unwrap();
                            }
                        }
                    }
                    Rvalue::PtrDerefFrozenField {
                        ptr,
                        struct_name,
                        field,
                    } => {
                        let c_struct = format!("fermix_frozen_{}", sanitize_c_ident(struct_name));
                        let field_c = sanitize_c_ident(field);
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ((const {c_struct} *)({}))->{field_c};",
                            emit_operand(ptr, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::FrozenFieldIndexGet {
                        target,
                        field,
                        index,
                    } => {
                        let field_c = sanitize_c_ident(field);
                        let idx_expr = emit_operand(index, inout_params);
                        let resilient_sname = if let Operand::Local(name) = target
                            && let Some(MirType::ResilientHandle(sname)) = var_types.get(name)
                        {
                            if let Some(len) = self.resilient_array_field_len(sname, field) {
                                self.emit_array_bounds_check(&pad, &idx_expr, index, len);
                            }
                            Some(sname.clone())
                        } else {
                            if let Operand::Local(name) = target
                                && let Some(MirType::FrozenStruct(sname)) = var_types.get(name)
                                && let Some(len) = self.frozen_array_field_len(sname, field)
                            {
                                self.emit_array_bounds_check(&pad, &idx_expr, index, len);
                            }
                            None
                        };
                        match target {
                            Operand::Local(name) if resilient_sname.is_some() => {
                                let c_impl = format!(
                                    "fermix_resilient_impl_{}",
                                    sanitize_c_ident(resilient_sname.as_deref().unwrap())
                                );
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = ((const {c_impl} *)({}))->{field_c}[(size_t)({idx_expr})];",
                                    sanitize_c_ident(name)
                                )
                                .unwrap();
                            }
                            Operand::Local(name) if inout_params.contains(name.as_str()) => {
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = {}->{field_c}[(size_t)({idx_expr})];",
                                    sanitize_c_ident(name)
                                )
                                .unwrap();
                            }
                            Operand::Local(name) => {
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = {}.{field_c}[(size_t)({idx_expr})];",
                                    sanitize_c_ident(name)
                                )
                                .unwrap();
                            }
                            _ => {
                                writeln!(
                                    self.out,
                                    "{pad}{dst_lval} = ({}).{field_c}[(size_t)({idx_expr})];",
                                    emit_operand(target, inout_params)
                                )
                                .unwrap();
                            }
                        }
                    }
                    Rvalue::ResilientAllocDefault { struct_name } => {
                        let vwt_fn = self.lookup_vwt_symbol(struct_name)?;
                        writeln!(self.out, "{pad}{{").unwrap();
                        writeln!(
                            self.out,
                            "{pad}    const FermixValueWitnessTable *_vwt = {vwt_fn}();"
                        )
                        .unwrap();
                        writeln!(
                            self.out,
                            "{pad}    void *_ptr = fermix_resilient_alloc(_vwt);"
                        )
                        .unwrap();
                        writeln!(self.out, "{pad}    _vwt->init_default(_ptr);").unwrap();
                        writeln!(self.out, "{pad}    {dst_lval} = _ptr;").unwrap();
                        writeln!(self.out, "{pad}}}").unwrap();
                    }
                    Rvalue::ResilientClone { struct_name, src } => {
                        let vwt_fn = self.lookup_vwt_symbol(struct_name)?;
                        let src_expr = emit_operand(src, inout_params);
                        writeln!(self.out, "{pad}{{").unwrap();
                        writeln!(
                            self.out,
                            "{pad}    const FermixValueWitnessTable *_vwt = {vwt_fn}();"
                        )
                        .unwrap();
                        writeln!(
                            self.out,
                            "{pad}    void *_ptr = fermix_resilient_alloc(_vwt);"
                        )
                        .unwrap();
                        writeln!(self.out, "{pad}    _vwt->init_with_copy(_ptr, {src_expr});")
                            .unwrap();
                        writeln!(self.out, "{pad}    {dst_lval} = _ptr;").unwrap();
                        writeln!(self.out, "{pad}}}").unwrap();
                    }
                    Rvalue::ResilientRuntimeSize { struct_name } => {
                        let vwt_fn = self.lookup_vwt_symbol(struct_name)?;
                        writeln!(self.out, "{pad}{dst_lval} = {vwt_fn}()->size;").unwrap();
                    }
                    Rvalue::ResilientRuntimeAlign { struct_name } => {
                        let vwt_fn = self.lookup_vwt_symbol(struct_name)?;
                        writeln!(self.out, "{pad}{dst_lval} = {vwt_fn}()->align;").unwrap();
                    }
                    Rvalue::ResilientLocalFieldGet {
                        self_ptr,
                        struct_name,
                        field,
                    } => {
                        let c_impl =
                            format!("fermix_resilient_impl_{}", sanitize_c_ident(struct_name));
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ((const {c_impl} *)({}))->{};",
                            emit_operand(self_ptr, inout_params),
                            sanitize_c_ident(field)
                        )
                        .unwrap();
                    }
                    Rvalue::ResilientExternFieldGet {
                        handle,
                        struct_name,
                        field,
                    } => {
                        let getter = self.lookup_resilient_getter(struct_name, field)?;
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = {getter}({});",
                            emit_operand(handle, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::EnumConstruct {
                        enum_name,
                        variant,
                        tag,
                        payload,
                    } => {
                        let c_enum = format!("fermix_enum_{}", sanitize_c_ident(enum_name));
                        if self.is_c89() {
                            writeln!(self.out, "{pad}({dst_lval}).tag = {tag}u;").unwrap();
                            if payload.is_empty() {
                                writeln!(self.out, "{pad}({dst_lval}).payload._fermix_unit = 0u;")
                                    .unwrap();
                            } else {
                                let v_ident = format!("v_{}", sanitize_c_ident(variant));
                                for (f, op) in payload {
                                    writeln!(
                                        self.out,
                                        "{pad}({dst_lval}).payload.{v_ident}.{} = {};",
                                        sanitize_c_ident(f),
                                        emit_operand(op, inout_params)
                                    )
                                    .unwrap();
                                }
                            }
                        } else if payload.is_empty() {
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = ({c_enum}){{ .tag = {tag}u, .payload = {{ ._fermix_unit = 0u }} }};"
                            )
                            .unwrap();
                        } else {
                            let v_ident = format!("v_{}", sanitize_c_ident(variant));
                            let inits = payload
                                .iter()
                                .map(|(f, op)| {
                                    format!(
                                        ".{} = {}",
                                        sanitize_c_ident(f),
                                        emit_operand(op, inout_params)
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = ({c_enum}){{ .tag = {tag}u, .payload = {{ .{v_ident} = {{ {inits} }} }} }};"
                            )
                            .unwrap();
                        }
                    }
                    Rvalue::EnumPayload {
                        scrutinee,
                        variant,
                        field,
                    } => {
                        let v_ident = format!("v_{}", sanitize_c_ident(variant));
                        let f_ident = sanitize_c_ident(field);
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({}).payload.{v_ident}.{f_ident};",
                            emit_operand(scrutinee, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::MakeDynObject {
                        interface_name,
                        concrete_type,
                        data_local,
                    } => {
                        let iface_id = sanitize_c_ident(interface_name);
                        let conc_id = sanitize_c_ident(concrete_type);
                        let dyn_ty = format!("fermix_dyn_{iface_id}");
                        let wt_sym = format!("fermix_witness_{iface_id}__{conc_id}");
                        let data_c = sanitize_c_ident(data_local);
                        let is_already_ptr = inout_params.contains(data_local.as_str())
                            || matches!(
                                var_types.get(data_local),
                                Some(MirType::Ptr | MirType::ResilientHandle(_))
                            );
                        let data_expr = if is_already_ptr {
                            format!("(void *){data_c}")
                        } else {
                            format!("(void *)&{data_c}")
                        };
                        if self.is_c89() {
                            writeln!(self.out, "{pad}({dst_lval}).data = {data_expr};").unwrap();
                            writeln!(self.out, "{pad}({dst_lval}).vtable = &{wt_sym};").unwrap();
                        } else {
                            writeln!(
                                self.out,
                                "{pad}{dst_lval} = ({dyn_ty}){{ .data = {data_expr}, .vtable = &{wt_sym} }};"
                            )
                            .unwrap();
                        }
                    }
                    Rvalue::DynCall {
                        receiver,
                        interface_name: _,
                        method,
                        args,
                    } => {
                        let recv_expr = emit_operand(receiver, inout_params);
                        let m_id = sanitize_c_ident(method);
                        let mut call_args = vec![format!("({recv_expr}).data")];
                        for a in args {
                            call_args.push(emit_operand(a, inout_params));
                        }
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({recv_expr}).vtable->{m_id}({});",
                            call_args.join(", ")
                        )
                        .unwrap();
                    }
                    Rvalue::AddrOfPlace { root, fields } => {
                        let base = sanitize_c_ident(root);
                        let is_ptr = inout_params.contains(root.as_str());
                        if fields.is_empty() {
                            if is_ptr {
                                writeln!(self.out, "{pad}{dst_lval} = {base};").unwrap();
                            } else {
                                writeln!(self.out, "{pad}{dst_lval} = (&{base});").unwrap();
                            }
                        } else {
                            let mut access = if is_ptr {
                                format!("{base}->{}", sanitize_c_ident(&fields[0]))
                            } else {
                                format!("{base}.{}", sanitize_c_ident(&fields[0]))
                            };
                            for f in &fields[1..] {
                                access.push('.');
                                access.push_str(&sanitize_c_ident(f));
                            }
                            writeln!(self.out, "{pad}{dst_lval} = (&({access}));").unwrap();
                        }
                    }
                    Rvalue::AddrOfIndex {
                        root,
                        fields,
                        index,
                    } => {
                        let base = sanitize_c_ident(root);
                        let is_ptr = inout_params.contains(root.as_str());
                        let idx_expr = emit_operand(index, inout_params);
                        let is_slice_root = fields.is_empty()
                            && matches!(var_types.get(root), Some(MirType::Slice(_)));
                        if fields.is_empty() {
                            if let Some(MirType::Array { len, .. }) = var_types.get(root) {
                                self.emit_array_bounds_check(&pad, &idx_expr, index, *len);
                            } else if is_slice_root {
                                let slice_expr = if is_ptr {
                                    format!("(*{base})")
                                } else {
                                    base.clone()
                                };
                                self.emit_slice_bounds_check(
                                    &pad,
                                    &slice_expr,
                                    &Operand::Local(root.clone()),
                                    &idx_expr,
                                    index,
                                );
                            }
                        } else if fields.len() == 1
                            && let Some(MirType::FrozenStruct(sname)) = var_types.get(root)
                            && let Some(len) = self.frozen_array_field_len(sname, &fields[0])
                        {
                            self.emit_array_bounds_check(&pad, &idx_expr, index, len);
                        }
                        let access = if is_slice_root {
                            if is_ptr {
                                format!("(*{base}).ptr[(size_t)({idx_expr})]")
                            } else {
                                format!("{base}.ptr[(size_t)({idx_expr})]")
                            }
                        } else if fields.is_empty() {
                            if is_ptr {
                                format!("(*{base})[(size_t)({idx_expr})]")
                            } else {
                                format!("{base}[(size_t)({idx_expr})]")
                            }
                        } else {
                            let mut acc = if is_ptr {
                                format!("{base}->{}", sanitize_c_ident(&fields[0]))
                            } else {
                                format!("{base}.{}", sanitize_c_ident(&fields[0]))
                            };
                            for f in &fields[1..] {
                                acc.push('.');
                                acc.push_str(&sanitize_c_ident(f));
                            }
                            format!("{acc}[(size_t)({idx_expr})]")
                        };
                        writeln!(self.out, "{pad}{dst_lval} = (&({access}));").unwrap();
                    }
                    Rvalue::DerefPtr(ptr_op) => {
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = (*({}));",
                            emit_operand(ptr_op, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::VolatileRead { ptr, val_ty } => {
                        let c_ty = mir_type_to_c(val_ty)?;
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = (*(volatile {c_ty}*)({}));",
                            emit_operand(ptr, inout_params)
                        )
                        .unwrap();
                    }
                    Rvalue::ArithIntrinsic { op, int_ty, args } => {
                        let sfx = mir_arith_type_suffix(int_ty)?;
                        let rendered_args = args
                            .iter()
                            .map(|a| emit_operand(a, inout_params))
                            .collect::<Vec<_>>()
                            .join(", ");
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = {}{sfx}({rendered_args});",
                            op.c_helper_prefix()
                        )
                        .unwrap();
                    }
                    Rvalue::BitfieldGet {
                        raw,
                        offset,
                        width,
                        int_ty,
                    } => {
                        let c_ty = mir_type_to_c(int_ty)?;
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({c_ty})fmx_bf_get((uint64_t)({}), (uint32_t)({}), (uint32_t)({}));",
                            emit_operand(raw, inout_params),
                            emit_operand(offset, inout_params),
                            emit_operand(width, inout_params),
                        )
                        .unwrap();
                    }
                    Rvalue::BitfieldSet {
                        raw,
                        offset,
                        width,
                        val,
                        int_ty,
                    } => {
                        let c_ty = mir_type_to_c(int_ty)?;
                        writeln!(
                            self.out,
                            "{pad}{dst_lval} = ({c_ty})fmx_bf_set((uint64_t)({}), (uint32_t)({}), (uint32_t)({}), (uint64_t)({}));",
                            emit_operand(raw, inout_params),
                            emit_operand(offset, inout_params),
                            emit_operand(width, inout_params),
                            emit_operand(val, inout_params),
                        )
                        .unwrap();
                    }
                    Rvalue::ArrayLit(elems) => {
                        if !elems.is_empty() {
                            if self.is_c89() || self.is_freestanding() {
                                for (idx, e) in elems.iter().enumerate() {
                                    writeln!(
                                        self.out,
                                        "{pad}({dst_lval})[{idx}] = {};",
                                        emit_operand(e, inout_params)
                                    )
                                    .unwrap();
                                }
                            } else {
                                let elem_c = match var_types.get(dst) {
                                    Some(MirType::Array { elem, .. }) => mir_type_to_c(elem)?,
                                    _ => "int64_t".to_string(),
                                };
                                let init_vals = elems
                                    .iter()
                                    .map(|e| emit_operand(e, inout_params))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                writeln!(
                                    self.out,
                                    "{pad}{{ const {elem_c} _fermix_arr_init[{}] = {{ {init_vals} }}; memcpy({dst_lval}, _fermix_arr_init, sizeof({dst_lval})); }}",
                                    elems.len()
                                )
                                .unwrap();
                            }
                        }
                    }
                    Rvalue::ArrayRepeat { value, len } => {
                        if *len > 0 {
                            let is_zero = matches!(
                                value,
                                Operand::Const(
                                    ConstValue::Bool(false)
                                        | ConstValue::I8(0)
                                        | ConstValue::U8(0)
                                        | ConstValue::I16(0)
                                        | ConstValue::U16(0)
                                        | ConstValue::I32(0)
                                        | ConstValue::U32(0)
                                        | ConstValue::I64(0)
                                        | ConstValue::U64(0)
                                        | ConstValue::Usize(0)
                                )
                            );
                            if is_zero && !self.is_freestanding() {
                                writeln!(
                                    self.out,
                                    "{pad}memset({dst_lval}, 0, sizeof({dst_lval}));"
                                )
                                .unwrap();
                            } else {
                                let elem_c = match var_types.get(dst) {
                                    Some(MirType::Array { elem, .. }) => mir_type_to_c(elem)?,
                                    _ => "int64_t".to_string(),
                                };
                                let val_c = emit_operand(value, inout_params);
                                if self.is_c89() || self.is_freestanding() {
                                    writeln!(
                                        self.out,
                                        "{pad}{{ size_t _fermix_rep_i; const {elem_c} _fermix_rep_val = {val_c}; for (_fermix_rep_i = 0; _fermix_rep_i < (size_t){len}u; _fermix_rep_i++) {{ ({dst_lval})[_fermix_rep_i] = _fermix_rep_val; }} }}"
                                    )
                                    .unwrap();
                                } else {
                                    writeln!(
                                        self.out,
                                        "{pad}{{ const {elem_c} _fermix_rep_val = {val_c}; for (size_t _fermix_rep_i = 0; _fermix_rep_i < (size_t){len}u; _fermix_rep_i++) {{ ({dst_lval})[_fermix_rep_i] = _fermix_rep_val; }} }}"
                                    )
                                    .unwrap();
                                }
                            }
                        }
                    }
                    Rvalue::FnAddr(fn_name) => {
                        let sym = self
                            .local_fn_symbols
                            .get(fn_name)
                            .cloned()
                            .unwrap_or_else(|| sanitize_c_ident(fn_name));
                        writeln!(self.out, "{pad}{dst_lval} = (void *)(uintptr_t){sym};").unwrap();
                    }
                    Rvalue::Call { target, args } => {
                        let callee = self.resolve_call_target(target)?;
                        let args_c = self.emit_call_args(target, args, inout_params)?;
                        writeln!(self.out, "{pad}{dst_lval} = {callee}({args_c});").unwrap();
                    }
                }
            }
            Statement::FrozenFieldSet {
                dst_struct,
                field,
                value,
            } => {
                let dst_c = sanitize_c_ident(dst_struct);
                let field_c = sanitize_c_ident(field);
                let val_expr = emit_operand(value, inout_params);
                let is_arr = matches!(
                    value,
                    Operand::Local(src_name) if matches!(var_types.get(src_name), Some(MirType::Array { .. }))
                );
                if is_arr {
                    if inout_params.contains(dst_struct.as_str()) {
                        writeln!(
                            self.out,
                            "{pad}memcpy({dst_c}->{field_c}, {val_expr}, sizeof({dst_c}->{field_c}));"
                        )
                        .unwrap();
                    } else {
                        writeln!(
                            self.out,
                            "{pad}memcpy({dst_c}.{field_c}, {val_expr}, sizeof({dst_c}.{field_c}));"
                        )
                        .unwrap();
                    }
                } else if inout_params.contains(dst_struct.as_str()) {
                    writeln!(self.out, "{pad}{dst_c}->{field_c} = {val_expr};").unwrap();
                } else {
                    writeln!(self.out, "{pad}{dst_c}.{field_c} = {val_expr};").unwrap();
                }
            }
            Statement::FrozenFieldIndexSet {
                dst_struct,
                field,
                index,
                value,
            } => {
                let dst_c = sanitize_c_ident(dst_struct);
                let field_c = sanitize_c_ident(field);
                let idx_expr = emit_operand(index, inout_params);
                let val_expr = emit_operand(value, inout_params);
                if let Some(MirType::ResilientHandle(sname)) = var_types.get(dst_struct) {
                    let sname = sname.clone();
                    if let Some(len) = self.resilient_array_field_len(&sname, field) {
                        self.emit_array_bounds_check(&pad, &idx_expr, index, len);
                    }
                    let c_impl = format!("fermix_resilient_impl_{}", sanitize_c_ident(&sname));
                    writeln!(
                        self.out,
                        "{pad}(({c_impl} *)({dst_c}))->{field_c}[(size_t)({idx_expr})] = {val_expr};"
                    )
                    .unwrap();
                } else {
                    if let Some(MirType::FrozenStruct(sname)) = var_types.get(dst_struct)
                        && let Some(len) = self.frozen_array_field_len(sname, field)
                    {
                        self.emit_array_bounds_check(&pad, &idx_expr, index, len);
                    }
                    if inout_params.contains(dst_struct.as_str()) {
                        writeln!(
                            self.out,
                            "{pad}{dst_c}->{field_c}[(size_t)({idx_expr})] = {val_expr};"
                        )
                        .unwrap();
                    } else {
                        writeln!(
                            self.out,
                            "{pad}{dst_c}.{field_c}[(size_t)({idx_expr})] = {val_expr};"
                        )
                        .unwrap();
                    }
                }
            }
            Statement::ArraySet {
                dst_array,
                index,
                value,
            } => {
                let arr_c = sanitize_c_ident(dst_array);
                let idx_expr = emit_operand(index, inout_params);
                let val_expr = emit_operand(value, inout_params);
                if let Some(MirType::Array { len, .. }) = var_types.get(dst_array) {
                    self.emit_array_bounds_check(&pad, &idx_expr, index, *len);
                }
                if inout_params.contains(dst_array.as_str()) {
                    writeln!(
                        self.out,
                        "{pad}(*{arr_c})[(size_t)({idx_expr})] = {val_expr};"
                    )
                    .unwrap();
                } else {
                    writeln!(self.out, "{pad}{arr_c}[(size_t)({idx_expr})] = {val_expr};").unwrap();
                }
            }
            Statement::SliceSet {
                dst_slice,
                index,
                value,
            } => {
                let slice_c = sanitize_c_ident(dst_slice);
                let slice_expr = if inout_params.contains(dst_slice.as_str()) {
                    format!("(*{slice_c})")
                } else {
                    slice_c
                };
                let idx_expr = emit_operand(index, inout_params);
                let val_expr = emit_operand(value, inout_params);
                self.emit_slice_bounds_check(
                    &pad,
                    &slice_expr,
                    &Operand::Local(dst_slice.clone()),
                    &idx_expr,
                    index,
                );
                writeln!(
                    self.out,
                    "{pad}({slice_expr}).ptr[(size_t)({idx_expr})] = {val_expr};"
                )
                .unwrap();
            }
            Statement::Parallel { branches } => {
                writeln!(
                    self.out,
                    "{pad}{{ /* fermix scoped parallel join (ADR-12) */"
                )
                .unwrap();
                for (b_idx, branch) in branches.iter().enumerate() {
                    writeln!(self.out, "{pad}    {{ /* parallel branch {b_idx} */").unwrap();
                    for inner in branch {
                        self.emit_statement(inner, var_types, inout_params, indent + 2)?;
                    }
                    writeln!(self.out, "{pad}    }}").unwrap();
                }
                writeln!(self.out, "{pad}}}").unwrap();
            }
            Statement::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let loop_id = self.loop_counter;
                self.loop_counter += 1;
                let var_c = sanitize_c_ident(var);
                let start_expr = emit_operand(start, inout_params);
                let end_expr = emit_operand(end, inout_params);
                let existing_ty = var_types.get(var).cloned();
                let counter_ty = existing_ty
                    .clone()
                    .or_else(|| infer_operand_type(start, var_types))
                    .or_else(|| infer_operand_type(end, var_types))
                    .unwrap_or(MirType::Usize);
                let counter_c_ty = mir_type_to_c(&counter_ty)?;
                let end_var = format!("_fermix_end_{loop_id}");

                writeln!(self.out, "{pad}{{").unwrap();
                writeln!(
                    self.out,
                    "{pad}    const {counter_c_ty} {end_var} = ({end_expr});"
                )
                .unwrap();
                if is_vectorizable_loop_body(body) {
                    writeln!(self.out, "{pad}    FERMIX_LOOP_VECTORIZE").unwrap();
                }
                if existing_ty.is_some() {
                    writeln!(
                        self.out,
                        "{pad}    for ({var_c} = ({start_expr}); {var_c} < {end_var}; ++{var_c}) {{"
                    )
                    .unwrap();
                } else if self.is_c89() {
                    writeln!(self.out, "{pad}    {counter_c_ty} {var_c};").unwrap();
                    writeln!(
                        self.out,
                        "{pad}    for ({var_c} = ({start_expr}); {var_c} < {end_var}; ++{var_c}) {{"
                    )
                    .unwrap();
                    var_types.insert(var.clone(), counter_ty);
                } else {
                    writeln!(
                        self.out,
                        "{pad}    for ({counter_c_ty} {var_c} = ({start_expr}); {var_c} < {end_var}; ++{var_c}) {{"
                    )
                    .unwrap();
                    var_types.insert(var.clone(), counter_ty);
                }

                let prev_bound = if let (Some(lo), Some(hi)) =
                    (const_int_value(start), const_int_value(end))
                    && lo >= 0
                    && hi >= lo
                    && !body_assigns_var(body, var)
                {
                    Some(self.loop_bounds.insert(var.clone(), (lo, hi)))
                } else {
                    None
                };
                let prev_slice_bound = if const_int_value(start) == Some(0)
                    && let Operand::Local(end_var_name) = end
                    && let Some(slice_name) = self.slice_len_vars.get(end_var_name).cloned()
                    && !body_assigns_var(body, var)
                    && !body_assigns_var(body, &slice_name)
                {
                    Some(self.slice_loop_bounds.insert(var.clone(), slice_name))
                } else {
                    None
                };

                for inner in body {
                    self.emit_statement(inner, var_types, inout_params, indent + 2)?;
                }

                if let Some(old) = prev_slice_bound {
                    match old {
                        Some(s) => {
                            self.slice_loop_bounds.insert(var.clone(), s);
                        }
                        None => {
                            self.slice_loop_bounds.remove(var);
                        }
                    }
                }
                if let Some(old) = prev_bound {
                    match old {
                        Some(b) => {
                            self.loop_bounds.insert(var.clone(), b);
                        }
                        None => {
                            self.loop_bounds.remove(var);
                        }
                    }
                }

                if existing_ty.is_none() {
                    var_types.remove(var);
                }
                writeln!(self.out, "{pad}    }}").unwrap();
                writeln!(self.out, "{pad}}}").unwrap();
            }
            Statement::ResilientLocalFieldSet {
                self_ptr,
                struct_name,
                field,
                value,
            } => {
                let c_impl = format!("fermix_resilient_impl_{}", sanitize_c_ident(struct_name));
                writeln!(
                    self.out,
                    "{pad}(({c_impl} *)({}))->{} = {};",
                    emit_operand(self_ptr, inout_params),
                    sanitize_c_ident(field),
                    emit_operand(value, inout_params)
                )
                .unwrap();
            }
            Statement::ResilientExternFieldSet {
                handle,
                struct_name,
                field,
                value,
            } => {
                let setter = self.lookup_resilient_setter(struct_name, field)?;
                writeln!(
                    self.out,
                    "{pad}{setter}({}, {});",
                    emit_operand(handle, inout_params),
                    emit_operand(value, inout_params)
                )
                .unwrap();
            }
            Statement::ResilientDestroy {
                handle,
                struct_name,
            } => {
                let vwt_fn = self.lookup_vwt_symbol(struct_name)?;
                writeln!(
                    self.out,
                    "{pad}fermix_resilient_free({vwt_fn}(), {});",
                    emit_operand(handle, inout_params)
                )
                .unwrap();
            }
            Statement::AssumeSliceMinLen { slice, min_len } => {
                let entry = self
                    .fn_proven_slice_min_lens
                    .entry(slice.clone())
                    .or_insert(0);
                if *min_len > *entry {
                    *entry = *min_len;
                }
            }
            Statement::AssumeSliceIdxLt { idx, slice } => {
                self.fn_proven_slice_idx_bounds
                    .insert(idx.clone(), slice.clone());
                self.active_slice_idx_bounds
                    .insert(idx.clone(), slice.clone());
            }
            Statement::WhereTrap { condition, message } => {
                let cond_expr = emit_operand(condition, inout_params);
                let trap_code = if self.is_audit() {
                    "FMX_TRAP_AUDIT"
                } else {
                    "FMX_TRAP_CONTRACT"
                };
                if self.is_freestanding() {
                    writeln!(
                        self.out,
                        "{pad}if (FMX_UNLIKELY(!({cond_expr}))) {{ FMX_TRAP({trap_code}); }}"
                    )
                    .unwrap();
                } else {
                    writeln!(
                        self.out,
                        "{pad}if (FMX_UNLIKELY(!({cond_expr}))) {{ FMX_TRAP_MSG({trap_code}, \"{}\"); }}",
                        escape_c_str(message)
                    )
                    .unwrap();
                }
            }
            Statement::CallVoid { target, args } => {
                let callee = self.resolve_call_target(target)?;
                let args_c = self.emit_call_args(target, args, inout_params)?;
                writeln!(self.out, "{pad}{callee}({args_c});").unwrap();
            }
            Statement::DynCallVoid {
                receiver,
                interface_name: _,
                method,
                args,
            } => {
                let recv_expr = emit_operand(receiver, inout_params);
                let m_id = sanitize_c_ident(method);
                let mut call_args = vec![format!("({recv_expr}).data")];
                for a in args {
                    call_args.push(emit_operand(a, inout_params));
                }
                writeln!(
                    self.out,
                    "{pad}({recv_expr}).vtable->{m_id}({});",
                    call_args.join(", ")
                )
                .unwrap();
            }
            Statement::Break => {
                writeln!(self.out, "{pad}break;").unwrap();
            }
            Statement::Continue => {
                writeln!(self.out, "{pad}continue;").unwrap();
            }
            Statement::PtrStore { ptr, value } => {
                writeln!(
                    self.out,
                    "{pad}*({}) = {};",
                    emit_operand(ptr, inout_params),
                    emit_operand(value, inout_params)
                )
                .unwrap();
            }
            Statement::VolatileWrite { ptr, val_ty, value } => {
                let c_ty = mir_type_to_c(val_ty)?;
                writeln!(
                    self.out,
                    "{pad}(*(volatile {c_ty}*)({}) = ({}));",
                    emit_operand(ptr, inout_params),
                    emit_operand(value, inout_params)
                )
                .unwrap();
            }
            Statement::PrintLine { label, value, ty } => {
                let expr = emit_operand(value, inout_params);
                let label_esc = escape_c_str(label);
                match ty {
                    MirType::I64 => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%\" PRId64 \"\\n\", (int64_t)({expr}));"
                    )
                    .unwrap(),
                    MirType::U64 => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%\" PRIu64 \"\\n\", (uint64_t)({expr}));"
                    )
                    .unwrap(),
                    MirType::Usize => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%zu\\n\", (size_t)({expr}));"
                    )
                    .unwrap(),
                    MirType::I32 | MirType::I16 | MirType::I8 => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%d\\n\", (int)({expr}));"
                    )
                    .unwrap(),
                    MirType::U32 | MirType::U16 | MirType::U8 => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%u\\n\", (unsigned)({expr}));"
                    )
                    .unwrap(),
                    MirType::Bool => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%s\\n\", ({expr}) ? \"true\" : \"false\");"
                    )
                    .unwrap(),
                    MirType::F32 | MirType::F64 => writeln!(
                        self.out,
                        "{pad}printf(\"{label_esc}=%.6f\\n\", (double)({expr}));"
                    )
                    .unwrap(),
                    MirType::Str => {
                        writeln!(self.out, "{pad}printf(\"{label_esc}=%s\\n\", ({expr}));").unwrap()
                    }
                    _ => {
                        return Err(C23Error::Codegen(format!(
                            "unsupported PrintLine type: {ty:?}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_terminator(
        &mut self,
        term: &Terminator,
        func: &MirFunction,
        ptr_vars: &HashSet<&str>,
        heap_locals: &[&str],
        fused_result_op: Option<&Operand>,
        cold_err_blocks: &HashSet<&str>,
    ) -> Result<(), C23Error> {
        match term {
            Terminator::Goto(label) => {
                writeln!(self.out, "    goto bb_{};", sanitize_c_ident(label)).unwrap();
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let cond_expr = if let Some(res_op) = fused_result_op {
                    format!("FMX_LIKELY(({}).tag == 0u)", emit_operand(res_op, ptr_vars))
                } else {
                    let raw = emit_operand(cond, ptr_vars);
                    let then_cold = cold_err_blocks.contains(then_bb.as_str());
                    let else_cold = cold_err_blocks.contains(else_bb.as_str());
                    if then_cold && !else_cold {
                        format!("FMX_UNLIKELY({raw})")
                    } else if else_cold && !then_cold {
                        format!("FMX_LIKELY({raw})")
                    } else {
                        raw
                    }
                };
                writeln!(
                    self.out,
                    "    if ({cond_expr}) {{ goto bb_{}; }} else {{ goto bb_{}; }}",
                    sanitize_c_ident(then_bb),
                    sanitize_c_ident(else_bb)
                )
                .unwrap();
            }
            Terminator::Return(Some(op)) => {
                let ret_expr = emit_operand(op, ptr_vars);
                if heap_locals.is_empty() {
                    if func.linkage == Linkage::EntryMain {
                        writeln!(self.out, "    return (int)({ret_expr});").unwrap();
                    } else {
                        writeln!(self.out, "    return {ret_expr};").unwrap();
                    }
                } else {
                    writeln!(self.out, "    {{").unwrap();
                    if func.linkage == Linkage::EntryMain {
                        writeln!(self.out, "        int _fermix_ret = (int)({ret_expr});").unwrap();
                    } else {
                        let ret_c = mir_type_to_c(&func.ret_ty)?;
                        writeln!(self.out, "        {ret_c} _fermix_ret = {ret_expr};").unwrap();
                    }
                    for var in heap_locals.iter().rev() {
                        writeln!(self.out, "        free({});", sanitize_c_ident(var)).unwrap();
                    }
                    writeln!(self.out, "        return _fermix_ret;").unwrap();
                    writeln!(self.out, "    }}").unwrap();
                }
            }
            Terminator::Return(None) => {
                for var in heap_locals.iter().rev() {
                    writeln!(self.out, "    free({});", sanitize_c_ident(var)).unwrap();
                }
                if func.linkage == Linkage::EntryMain {
                    writeln!(self.out, "    return 0;").unwrap();
                } else {
                    writeln!(self.out, "    return;").unwrap();
                }
            }
            Terminator::SwitchTag {
                scrutinee,
                cases,
                default_bb,
            } => {
                let scrut_expr = emit_operand(scrutinee, ptr_vars);
                writeln!(self.out, "    switch (({scrut_expr}).tag) {{").unwrap();
                for (tag, target_bb) in cases {
                    writeln!(
                        self.out,
                        "        case {tag}u: goto bb_{};",
                        sanitize_c_ident(target_bb)
                    )
                    .unwrap();
                }
                writeln!(
                    self.out,
                    "        default: goto bb_{};",
                    sanitize_c_ident(default_bb)
                )
                .unwrap();
                writeln!(self.out, "    }}").unwrap();
            }
            Terminator::SwitchInt {
                scrutinee,
                cases,
                default_bb,
            } => {
                let scrut_expr = emit_operand(scrutinee, ptr_vars);
                writeln!(self.out, "    switch ((int64_t)({scrut_expr})) {{").unwrap();
                for (val, target_bb) in cases {
                    if self.is_c89() {
                        writeln!(
                            self.out,
                            "        case {val}: goto bb_{};",
                            sanitize_c_ident(target_bb)
                        )
                        .unwrap();
                    } else {
                        writeln!(
                            self.out,
                            "        case {val}LL: goto bb_{};",
                            sanitize_c_ident(target_bb)
                        )
                        .unwrap();
                    }
                }
                writeln!(
                    self.out,
                    "        default: goto bb_{};",
                    sanitize_c_ident(default_bb)
                )
                .unwrap();
                writeln!(self.out, "    }}").unwrap();
            }
            Terminator::Trap(msg) => {
                if msg.contains("unreachable") || msg.contains("exhaustive") {
                    writeln!(self.out, "    FMX_UNREACHABLE();").unwrap();
                } else {
                    self.emit_trap_stmt("    ", "FMX_TRAP_CONTRACT", msg);
                }
            }
        }
        Ok(())
    }

    fn lookup_vwt_symbol(&self, struct_name: &str) -> Result<String, C23Error> {
        if let Some(vwt) = self.local_resilient_vwts.get(struct_name) {
            return Ok(vwt.vwt_symbol.clone());
        }
        if let Some(ext) = self.extern_resilient_syms.get(struct_name) {
            return Ok(ext.vwt_symbol.clone());
        }
        Err(C23Error::Codegen(format!(
            "unknown resilient struct `{struct_name}`"
        )))
    }

    fn lookup_resilient_getter(&self, struct_name: &str, field: &str) -> Result<String, C23Error> {
        if let Some(ext) = self.extern_resilient_syms.get(struct_name)
            && let Some((_, getter, _)) = ext.fields.get(field)
        {
            return Ok(getter.clone());
        }
        if let Some(vwt) = self.local_resilient_vwts.get(struct_name)
            && let Some(pf) = vwt.public_fields.iter().find(|f| f.name == field)
        {
            return Ok(pf.getter_symbol.clone());
        }
        Err(C23Error::Codegen(format!(
            "unknown resilient public field `{struct_name}.{field}`"
        )))
    }

    fn lookup_resilient_setter(&self, struct_name: &str, field: &str) -> Result<String, C23Error> {
        if let Some(ext) = self.extern_resilient_syms.get(struct_name)
            && let Some((_, _, setter)) = ext.fields.get(field)
        {
            return Ok(setter.clone());
        }
        if let Some(vwt) = self.local_resilient_vwts.get(struct_name)
            && let Some(pf) = vwt.public_fields.iter().find(|f| f.name == field)
        {
            return Ok(pf.setter_symbol.clone());
        }
        Err(C23Error::Codegen(format!(
            "unknown resilient public field `{struct_name}.{field}`"
        )))
    }

    fn resolve_call_target(&self, target: &CallTarget) -> Result<String, C23Error> {
        match target {
            CallTarget::Local(name) => self
                .local_fn_symbols
                .get(name)
                .cloned()
                .ok_or_else(|| C23Error::Codegen(format!("unknown local function `{name}`"))),
            CallTarget::Extern { module, name } => self
                .extern_fn_symbols
                .get(&(module.clone(), name.clone()))
                .cloned()
                .ok_or_else(|| {
                    C23Error::Codegen(format!("unknown extern function `{module}::{name}`"))
                }),
            CallTarget::ExternC(name) => {
                if self.extern_c_fn_inout_params.contains_key(name) {
                    Ok(sanitize_c_ident(name))
                } else {
                    Err(C23Error::Codegen(format!(
                        "unknown extern \"C\" function `{name}`"
                    )))
                }
            }
        }
    }
}

fn infer_operand_type(op: &Operand, var_types: &HashMap<String, MirType>) -> Option<MirType> {
    match op {
        Operand::Local(name) => var_types.get(name).cloned(),
        Operand::Const(c) => Some(match c {
            ConstValue::Bool(_) => MirType::Bool,
            ConstValue::I8(_) => MirType::I8,
            ConstValue::U8(_) => MirType::U8,
            ConstValue::I16(_) => MirType::I16,
            ConstValue::U16(_) => MirType::U16,
            ConstValue::I32(_) => MirType::I32,
            ConstValue::U32(_) => MirType::U32,
            ConstValue::I64(_) => MirType::I64,
            ConstValue::U64(_) => MirType::U64,
            ConstValue::Usize(_) => MirType::Usize,
            ConstValue::F32(_) => MirType::F32,
            ConstValue::F64(_) => MirType::F64,
            ConstValue::Str(_) => MirType::Str,
        }),
    }
}

impl<'a> LoweringCtx<'a> {
    fn frozen_array_field_len(&self, struct_name: &str, field: &str) -> Option<usize> {
        self.frozen_layouts.get(struct_name).and_then(|layout| {
            layout.fields.iter().find_map(|f| {
                if f.name == field
                    && let AbiType::Array { len, .. } = f.ty
                {
                    Some(len)
                } else {
                    None
                }
            })
        })
    }

    fn resilient_array_field_len(&self, struct_name: &str, field: &str) -> Option<usize> {
        self.local_resilient_vwts.get(struct_name).and_then(|vwt| {
            vwt.concrete_layout.fields.iter().find_map(|f| {
                if f.name == field
                    && let AbiType::Array { len, .. } = f.ty
                {
                    Some(len)
                } else {
                    None
                }
            })
        })
    }

    fn invalidate_slice_tracking(&mut self, var: &str) {
        self.slice_len_vars.remove(var);
        self.slice_len_vars
            .retain(|_, slice_name| slice_name != var);
        self.known_slice_lens.remove(var);
        self.fn_proven_slice_min_lens.remove(var);
        self.fn_proven_slice_idx_bounds.remove(var);
        self.fn_proven_slice_idx_bounds
            .retain(|_, slice_name| slice_name != var);
        self.active_slice_idx_bounds.remove(var);
        self.active_slice_idx_bounds
            .retain(|_, slice_name| slice_name != var);
        self.active_slice_window_bounds.remove(var);
        self.active_slice_window_bounds
            .retain(|_, (slice_name, _)| slice_name != var);
        self.var_add_const.remove(var);
        self.var_add_const
            .retain(|_, (base_var, _)| base_var != var);
    }

    fn emit_array_bounds_check(&mut self, pad: &str, idx_expr: &str, index: &Operand, len: usize) {
        if is_index_statically_in_bounds(index, len, &self.loop_bounds) {
            return;
        }
        if self.is_freestanding() {
            writeln!(
                self.out,
                "{pad}if (FMX_UNLIKELY((size_t)({idx_expr}) >= (size_t){len}u)) {{ FMX_TRAP(FMX_TRAP_OOB); }}"
            )
            .unwrap();
        } else {
            writeln!(
                self.out,
                "{pad}if (FMX_UNLIKELY((size_t)({idx_expr}) >= (size_t){len}u)) {{ FMX_TRAP_MSG(FMX_TRAP_OOB, \"array index out of bounds\"); }}"
            )
            .unwrap();
        }
    }

    fn emit_slice_bounds_check(
        &mut self,
        pad: &str,
        slice_expr: &str,
        slice: &Operand,
        idx_expr: &str,
        index: &Operand,
    ) {
        if let Operand::Local(slice_name) = slice {
            if let Operand::Local(idx_name) = index {
                if self.slice_loop_bounds.get(idx_name).map(String::as_str)
                    == Some(slice_name.as_str())
                {
                    return;
                }
                if self
                    .active_slice_idx_bounds
                    .get(idx_name)
                    .map(String::as_str)
                    == Some(slice_name.as_str())
                {
                    return;
                }
                if let Some((w_slice, w_n)) = self.active_slice_window_bounds.get(idx_name)
                    && w_slice == slice_name
                    && *w_n >= 1
                {
                    return;
                }
                if let Some((base_var, offset_k)) = self.var_add_const.get(idx_name)
                    && *offset_k >= 0
                    && let Some((w_slice, w_n)) = self.active_slice_window_bounds.get(base_var)
                    && w_slice == slice_name
                    && (*offset_k as u128) < *w_n
                {
                    return;
                }
            }
            if let Some(&known_len) = self.known_slice_lens.get(slice_name)
                && is_index_statically_in_bounds(index, known_len, &self.loop_bounds)
            {
                return;
            }
            if let Some(&min_len) = self.fn_proven_slice_min_lens.get(slice_name)
                && is_index_statically_in_bounds(index, min_len, &self.loop_bounds)
            {
                return;
            }
        }
        if self.is_freestanding() {
            writeln!(
                self.out,
                "{pad}if (FMX_UNLIKELY((size_t)({idx_expr}) >= ({slice_expr}).len)) {{ FMX_TRAP(FMX_TRAP_OOB); }}"
            )
            .unwrap();
        } else {
            writeln!(
                self.out,
                "{pad}if (FMX_UNLIKELY((size_t)({idx_expr}) >= ({slice_expr}).len)) {{ FMX_TRAP_MSG(FMX_TRAP_OOB, \"slice index out of bounds\"); }}"
            )
            .unwrap();
        }
    }
}

fn const_int_value(op: &Operand) -> Option<i128> {
    match op {
        Operand::Const(ConstValue::I8(v)) => Some(*v as i128),
        Operand::Const(ConstValue::U8(v)) => Some(*v as i128),
        Operand::Const(ConstValue::I16(v)) => Some(*v as i128),
        Operand::Const(ConstValue::U16(v)) => Some(*v as i128),
        Operand::Const(ConstValue::I32(v)) => Some(*v as i128),
        Operand::Const(ConstValue::U32(v)) => Some(*v as i128),
        Operand::Const(ConstValue::I64(v)) => Some(*v as i128),
        Operand::Const(ConstValue::U64(v)) => Some(*v as i128),
        Operand::Const(ConstValue::Usize(v)) => Some(*v as i128),
        _ => None,
    }
}

fn is_index_statically_in_bounds(
    index: &Operand,
    len: usize,
    loop_bounds: &HashMap<String, (i128, i128)>,
) -> bool {
    if let Some(v) = const_int_value(index) {
        return v >= 0 && (v as u128) < (len as u128);
    }
    if let Operand::Local(name) = index
        && let Some(&(lo, hi)) = loop_bounds.get(name)
    {
        return lo >= 0 && hi >= lo && (hi as u128) <= (len as u128);
    }
    false
}

fn body_assigns_var(stmts: &[Statement], var: &str) -> bool {
    stmts.iter().any(|s| match s {
        Statement::Assign { dst, .. } => dst == var,
        Statement::ForRange {
            var: inner_var,
            body,
            ..
        } => inner_var == var || body_assigns_var(body, var),
        Statement::Parallel { branches } => branches.iter().any(|b| body_assigns_var(b, var)),
        _ => false,
    })
}

/// Checks whether a `ForRange` loop body is free of opaque calls, traps, or I/O
/// so emitting `FERMIX_LOOP_VECTORIZE` (`GCC ivdep` / `clang loop vectorize(enable)`) is safe.
fn is_vectorizable_loop_body(body: &[Statement]) -> bool {
    if body.is_empty() {
        return false;
    }
    body.iter().all(|stmt| match stmt {
        Statement::Assign { rvalue, .. } => !matches!(
            rvalue,
            Rvalue::Call { .. }
                | Rvalue::DynCall { .. }
                | Rvalue::ResilientAllocDefault { .. }
                | Rvalue::ResilientClone { .. }
                | Rvalue::ResilientExternFieldGet { .. }
        ),
        Statement::FrozenFieldSet { .. }
        | Statement::FrozenFieldIndexSet { .. }
        | Statement::ArraySet { .. }
        | Statement::SliceSet { .. } => true,
        Statement::ForRange { body: inner, .. } => is_vectorizable_loop_body(inner),
        Statement::Parallel { .. }
        | Statement::Break
        | Statement::Continue
        | Statement::CallVoid { .. }
        | Statement::DynCallVoid { .. }
        | Statement::PrintLine { .. }
        | Statement::AssumeSliceMinLen { .. }
        | Statement::AssumeSliceIdxLt { .. }
        | Statement::WhereTrap { .. }
        | Statement::ResilientLocalFieldSet { .. }
        | Statement::ResilientExternFieldSet { .. }
        | Statement::ResilientDestroy { .. }
        | Statement::PtrStore { .. }
        | Statement::VolatileWrite { .. } => false,
    })
}

fn compute_extern_resilient_symbols(
    ext: &ExternResilientDecl,
) -> Result<ExternResilientSymbols, C23Error> {
    let module_segments: Vec<String> = ext
        .module
        .split("::")
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    let make_key = |sym_name: String, sig: String, kind: SymbolKind| SymbolKey {
        module_path: module_segments.clone(),
        name: sym_name,
        abi_version: ext.abi_version,
        pin_minor_version: false,
        signature: sig,
        kind,
    };

    let vwt_symbol = mangle_symbol(&make_key(
        format!("{}_vwt", ext.name),
        format!("()->ptr<vwt:{}>", ext.name),
        SymbolKind::ValueWitnessTable,
    ));

    let mut fields = HashMap::new();
    for (field_name, field_ty) in &ext.public_fields {
        let abi_ty = field_ty.to_abi_type().ok_or_else(|| {
            C23Error::Codegen(format!(
                "unsupported extern resilient public field type `{field_ty:?}`"
            ))
        })?;
        let ty_fp = abi_ty.fingerprint();
        let getter = mangle_symbol(&make_key(
            format!("{}_get_{field_name}", ext.name),
            format!("(ptr<{}>)->{ty_fp}", ext.name),
            SymbolKind::ResilientFieldGetter,
        ));
        let setter = mangle_symbol(&make_key(
            format!("{}_set_{field_name}", ext.name),
            format!("(ptr<{}>,{ty_fp})->unit", ext.name),
            SymbolKind::ResilientFieldSetter,
        ));
        fields.insert(field_name.clone(), (field_ty.clone(), getter, setter));
    }

    Ok(ExternResilientSymbols { vwt_symbol, fields })
}

fn mangle_function_symbol_from_fps(
    module: &str,
    name: &str,
    abi_version: AbiVersion,
    param_fps: &[String],
    ret_ty: &MirType,
) -> String {
    let module_segments: Vec<String> = module
        .split("::")
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    let param_sig = param_fps.join(",");
    let sig = format!("({param_sig})->{}", ret_ty.abi_fingerprint());
    mangle_symbol(&SymbolKey {
        module_path: module_segments,
        name: name.to_string(),
        abi_version,
        pin_minor_version: false,
        signature: sig,
        kind: SymbolKind::Function,
    })
}

fn sanitize_c_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        format!("q_{out}")
    } else {
        out
    }
}

fn escape_c_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn slice_c_name(elem: &MirType) -> String {
    format!("fermix_slice_{}", sanitize_c_ident(&elem.abi_fingerprint()))
}

fn result_c_name(ok: &MirType, err: &MirType) -> String {
    format!(
        "fermix_result_{}__{}",
        sanitize_c_ident(&ok.abi_fingerprint()),
        sanitize_c_ident(&err.abi_fingerprint())
    )
}

fn mir_arith_type_suffix(ty: &MirType) -> Result<&'static str, C23Error> {
    match ty {
        MirType::I8 => Ok("i8"),
        MirType::I16 => Ok("i16"),
        MirType::I32 => Ok("i32"),
        MirType::I64 => Ok("i64"),
        MirType::U8 => Ok("u8"),
        MirType::U16 => Ok("u16"),
        MirType::U32 => Ok("u32"),
        MirType::U64 => Ok("u64"),
        other => Err(C23Error::Codegen(format!(
            "unsupported integer type `{other:?}` for three-state arithmetic intrinsic"
        ))),
    }
}

fn mir_type_to_c(ty: &MirType) -> Result<String, C23Error> {
    Ok(match ty {
        MirType::Unit => "void".to_string(),
        MirType::Bool => "bool".to_string(),
        MirType::I8 => "int8_t".to_string(),
        MirType::U8 => "uint8_t".to_string(),
        MirType::I16 => "int16_t".to_string(),
        MirType::U16 => "uint16_t".to_string(),
        MirType::I32 => "int32_t".to_string(),
        MirType::U32 => "uint32_t".to_string(),
        MirType::I64 => "int64_t".to_string(),
        MirType::U64 => "uint64_t".to_string(),
        MirType::Isize => "ptrdiff_t".to_string(),
        MirType::Usize => "size_t".to_string(),
        MirType::F32 => "float".to_string(),
        MirType::F64 => "double".to_string(),
        MirType::Ptr | MirType::ResilientHandle(_) => "void *".to_string(),
        MirType::Str => "const char *".to_string(),
        MirType::Slice(elem) => slice_c_name(elem),
        MirType::Result { ok, err } => result_c_name(ok, err),
        MirType::FrozenStruct(name) => format!("fermix_frozen_{}", sanitize_c_ident(name)),
        MirType::Enum(name) => format!("fermix_enum_{}", sanitize_c_ident(name)),
        MirType::DynInterface(name) => format!("fermix_dyn_{}", sanitize_c_ident(name)),
        MirType::MutPtr(inner) => format!("{} *", mir_type_to_c(inner)?),
        MirType::Array { .. } => {
            return Err(C23Error::Codegen(
                "array types must be declared via mir_var_decl".to_string(),
            ));
        }
    })
}

fn mir_var_decl(ty: &MirType, name: &str) -> Result<String, C23Error> {
    match ty {
        MirType::Array { elem, len } => Ok(format!("{} {name}[{len}]", mir_type_to_c(elem)?)),
        _ => Ok(format!("{} {name}", mir_type_to_c(ty)?)),
    }
}

fn mir_inout_param_decl(ty: &MirType, name: &str) -> Result<String, C23Error> {
    match ty {
        MirType::Array { elem, len } => Ok(format!(
            "{} (*FMX_RESTRICT {name})[{len}]",
            mir_type_to_c(elem)?
        )),
        _ => Ok(format!("{} * FMX_RESTRICT {name}", mir_type_to_c(ty)?)),
    }
}

fn mir_heap_ptr_decl(ty: &MirType, name: &str) -> Result<String, C23Error> {
    match ty {
        MirType::Array { elem, len } => Ok(format!("{} (*{name})[{len}]", mir_type_to_c(elem)?)),
        _ => Ok(format!("{} *{name}", mir_type_to_c(ty)?)),
    }
}

fn mir_heap_ptr_cast(ty: &MirType) -> Result<String, C23Error> {
    match ty {
        MirType::Array { elem, len } => Ok(format!("{} (*)[{len}]", mir_type_to_c(elem)?)),
        _ => Ok(format!("{} *", mir_type_to_c(ty)?)),
    }
}

fn mir_sizeof_type(ty: &MirType) -> Result<String, C23Error> {
    match ty {
        MirType::Array { elem, len } => Ok(format!("{}[{len}]", mir_type_to_c(elem)?)),
        _ => mir_type_to_c(ty),
    }
}

fn abi_type_to_c_type(ty: &AbiType) -> Result<String, C23Error> {
    Ok(match ty {
        AbiType::Primitive(p) => match p {
            PrimitiveType::Unit => "uint8_t".to_string(),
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
        AbiType::Ptr => "void *".to_string(),
        AbiType::FrozenStruct(layout) => {
            format!("fermix_frozen_{}", sanitize_c_ident(&layout.name))
        }
        AbiType::Enum(layout) => {
            format!("fermix_enum_{}", sanitize_c_ident(&layout.name))
        }
        other => {
            return Err(C23Error::Codegen(format!(
                "unsupported AbiType in C23 field position: {other:?}"
            )));
        }
    })
}

fn abi_type_to_c_decl(ty: &AbiType, field_name: &str) -> Result<String, C23Error> {
    match ty {
        AbiType::Array { elem, len } => {
            Ok(format!("{} {field_name}[{len}]", abi_type_to_c_type(elem)?))
        }
        _ => Ok(format!("{} {field_name}", abi_type_to_c_type(ty)?)),
    }
}

fn emit_operand(op: &Operand, inout_params: &HashSet<&str>) -> String {
    match op {
        Operand::Local(name) => {
            let c_name = sanitize_c_ident(name);
            if inout_params.contains(name.as_str()) {
                format!("(*{c_name})")
            } else {
                c_name
            }
        }
        Operand::Const(c) => emit_const(c),
    }
}

fn emit_const(c: &ConstValue) -> String {
    match c {
        ConstValue::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        ConstValue::I8(v) => format!("((int8_t){v})"),
        ConstValue::U8(v) => format!("((uint8_t){v}u)"),
        ConstValue::I16(v) => format!("((int16_t){v})"),
        ConstValue::U16(v) => format!("((uint16_t){v}u)"),
        ConstValue::I32(v) => format!("INT32_C({v})"),
        ConstValue::U32(v) => format!("UINT32_C({v})"),
        ConstValue::I64(v) => format!("INT64_C({v})"),
        ConstValue::U64(v) => format!("UINT64_C({v})"),
        ConstValue::Usize(v) => format!("((size_t){v}u)"),
        ConstValue::F32(v) => format!("{v:.6}f"),
        ConstValue::F64(v) => format!("{v:.6}"),
        ConstValue::Str(s) => format!("\"{}\"", escape_c_str(s)),
    }
}

/// Standard C library functions already declared by `<stdio.h>`, `<stdlib.h>`,
/// and `<string.h>` in the C23 preamble; skipping duplicate `extern` prototypes
/// avoids signature conflicts (e.g., `size_t strlen` vs `int64_t strlen`).
fn is_c_stdlib_header_fn(name: &str) -> bool {
    matches!(
        name,
        "strlen"
            | "strcmp"
            | "strncmp"
            | "strcpy"
            | "strncpy"
            | "strcat"
            | "strchr"
            | "strstr"
            | "memcpy"
            | "memmove"
            | "memset"
            | "memcmp"
            | "puts"
            | "putchar"
            | "printf"
            | "fprintf"
            | "sprintf"
            | "snprintf"
            | "fopen"
            | "fclose"
            | "fread"
            | "fwrite"
            | "fflush"
            | "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "exit"
            | "abort"
            | "atoi"
            | "atol"
            | "strtol"
    )
}

fn binop_to_c(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

fn is_cold_err_block(bb: &crate::mir::BasicBlock) -> bool {
    match &bb.terminator {
        Terminator::Trap(_) => true,
        Terminator::Return(Some(_)) => bb.statements.iter().any(|stmt| {
            matches!(
                stmt,
                Statement::Assign {
                    rvalue: Rvalue::ResultErr { .. } | Rvalue::MakeResultErr { .. },
                    ..
                }
            )
        }),
        _ => false,
    }
}

fn count_operand_mentions<'a>(op: &'a Operand, counts: &mut HashMap<&'a str, usize>) {
    if let Operand::Local(name) = op {
        *counts.entry(name.as_str()).or_insert(0) += 1;
    }
}

fn count_rvalue_mentions<'a>(rvalue: &'a Rvalue, counts: &mut HashMap<&'a str, usize>) {
    match rvalue {
        Rvalue::Use(op)
        | Rvalue::Unary { operand: op, .. }
        | Rvalue::Cast { val: op, .. }
        | Rvalue::SliceLen(op)
        | Rvalue::ResultIsOk(op)
        | Rvalue::ResultUnwrapOk(op)
        | Rvalue::ResultUnwrapErr(op)
        | Rvalue::FrozenFieldGet { target: op, .. }
        | Rvalue::PtrDerefFrozenField { ptr: op, .. }
        | Rvalue::ResilientClone { src: op, .. }
        | Rvalue::ResilientLocalFieldGet { self_ptr: op, .. }
        | Rvalue::ResilientExternFieldGet { handle: op, .. }
        | Rvalue::EnumPayload { scrutinee: op, .. }
        | Rvalue::DerefPtr(op)
        | Rvalue::VolatileRead { ptr: op, .. }
        | Rvalue::MakeResultOk { value: op, .. }
        | Rvalue::MakeResultErr { value: op, .. }
        | Rvalue::ResultOk { value: op, .. }
        | Rvalue::ResultErr { value: op, .. } => count_operand_mentions(op, counts),
        Rvalue::Binary { lhs, rhs, .. } => {
            count_operand_mentions(lhs, counts);
            count_operand_mentions(rhs, counts);
        }
        Rvalue::MakeSlice {
            array_local, len, ..
        } => {
            *counts.entry(array_local.as_str()).or_insert(0) += 1;
            count_operand_mentions(len, counts);
        }
        Rvalue::SliceIndex { slice, index } => {
            count_operand_mentions(slice, counts);
            count_operand_mentions(index, counts);
        }
        Rvalue::ArrayGet { array, index } => {
            count_operand_mentions(array, counts);
            count_operand_mentions(index, counts);
        }
        Rvalue::FrozenStructInit { fields, .. } => {
            for (_, op) in fields {
                count_operand_mentions(op, counts);
            }
        }
        Rvalue::FrozenFieldIndexGet { target, index, .. } => {
            count_operand_mentions(target, counts);
            count_operand_mentions(index, counts);
        }
        Rvalue::ArrayLit(elems) => {
            for op in elems {
                count_operand_mentions(op, counts);
            }
        }
        Rvalue::ArithIntrinsic { args, .. } => {
            for op in args {
                count_operand_mentions(op, counts);
            }
        }
        Rvalue::BitfieldGet {
            raw, offset, width, ..
        } => {
            count_operand_mentions(raw, counts);
            count_operand_mentions(offset, counts);
            count_operand_mentions(width, counts);
        }
        Rvalue::BitfieldSet {
            raw,
            offset,
            width,
            val,
            ..
        } => {
            count_operand_mentions(raw, counts);
            count_operand_mentions(offset, counts);
            count_operand_mentions(width, counts);
            count_operand_mentions(val, counts);
        }
        Rvalue::ArrayRepeat { value, .. } => {
            count_operand_mentions(value, counts);
        }
        Rvalue::FnAddr(_)
        | Rvalue::ResilientAllocDefault { .. }
        | Rvalue::ResilientRuntimeSize { .. }
        | Rvalue::ResilientRuntimeAlign { .. } => {}
        Rvalue::EnumConstruct { payload, .. } => {
            for (_, op) in payload {
                count_operand_mentions(op, counts);
            }
        }
        Rvalue::MakeDynObject { data_local, .. } => {
            *counts.entry(data_local.as_str()).or_insert(0) += 1;
        }
        Rvalue::DynCall { receiver, args, .. } => {
            count_operand_mentions(receiver, counts);
            for arg in args {
                count_operand_mentions(arg, counts);
            }
        }
        Rvalue::AddrOfPlace { root, .. } => {
            *counts.entry(root.as_str()).or_insert(0) += 1;
        }
        Rvalue::AddrOfIndex { root, index, .. } => {
            *counts.entry(root.as_str()).or_insert(0) += 1;
            count_operand_mentions(index, counts);
        }
        Rvalue::Call { args, .. } => {
            for arg in args {
                count_operand_mentions(arg, counts);
            }
        }
    }
}

fn count_stmt_mentions<'a>(stmt: &'a Statement, counts: &mut HashMap<&'a str, usize>) {
    match stmt {
        Statement::Assign { dst, rvalue } => {
            *counts.entry(dst.as_str()).or_insert(0) += 1;
            count_rvalue_mentions(rvalue, counts);
        }
        Statement::FrozenFieldSet {
            dst_struct, value, ..
        } => {
            *counts.entry(dst_struct.as_str()).or_insert(0) += 1;
            count_operand_mentions(value, counts);
        }
        Statement::FrozenFieldIndexSet {
            dst_struct,
            index,
            value,
            ..
        } => {
            *counts.entry(dst_struct.as_str()).or_insert(0) += 1;
            count_operand_mentions(index, counts);
            count_operand_mentions(value, counts);
        }
        Statement::ArraySet {
            dst_array,
            index,
            value,
        } => {
            *counts.entry(dst_array.as_str()).or_insert(0) += 1;
            count_operand_mentions(index, counts);
            count_operand_mentions(value, counts);
        }
        Statement::SliceSet {
            dst_slice,
            index,
            value,
        } => {
            *counts.entry(dst_slice.as_str()).or_insert(0) += 1;
            count_operand_mentions(index, counts);
            count_operand_mentions(value, counts);
        }
        Statement::Parallel { branches } => {
            for branch in branches {
                for inner in branch {
                    count_stmt_mentions(inner, counts);
                }
            }
        }
        Statement::ForRange {
            var,
            start,
            end,
            body,
        } => {
            *counts.entry(var.as_str()).or_insert(0) += 1;
            count_operand_mentions(start, counts);
            count_operand_mentions(end, counts);
            for inner in body {
                count_stmt_mentions(inner, counts);
            }
        }
        Statement::Break | Statement::Continue => {}
        Statement::ResilientLocalFieldSet {
            self_ptr, value, ..
        } => {
            count_operand_mentions(self_ptr, counts);
            count_operand_mentions(value, counts);
        }
        Statement::ResilientExternFieldSet { handle, value, .. } => {
            count_operand_mentions(handle, counts);
            count_operand_mentions(value, counts);
        }
        Statement::ResilientDestroy { handle, .. } => {
            count_operand_mentions(handle, counts);
        }
        Statement::AssumeSliceMinLen { .. } | Statement::AssumeSliceIdxLt { .. } => {}
        Statement::WhereTrap { condition, .. } => {
            count_operand_mentions(condition, counts);
        }
        Statement::CallVoid { args, .. } => {
            for arg in args {
                count_operand_mentions(arg, counts);
            }
        }
        Statement::DynCallVoid { receiver, args, .. } => {
            count_operand_mentions(receiver, counts);
            for arg in args {
                count_operand_mentions(arg, counts);
            }
        }
        Statement::PtrStore { ptr, value } | Statement::VolatileWrite { ptr, value, .. } => {
            count_operand_mentions(ptr, counts);
            count_operand_mentions(value, counts);
        }
        Statement::PrintLine { value, .. } => {
            count_operand_mentions(value, counts);
        }
    }
}

fn count_local_mentions<'a>(func: &'a MirFunction) -> HashMap<&'a str, usize> {
    let mut counts: HashMap<&'a str, usize> = HashMap::new();
    for bb in &func.blocks {
        for stmt in &bb.statements {
            count_stmt_mentions(stmt, &mut counts);
        }
        match &bb.terminator {
            Terminator::Goto(_) | Terminator::Trap(_) | Terminator::Return(None) => {}
            Terminator::Branch { cond, .. } => count_operand_mentions(cond, &mut counts),
            Terminator::SwitchTag { scrutinee, .. } | Terminator::SwitchInt { scrutinee, .. } => {
                count_operand_mentions(scrutinee, &mut counts)
            }
            Terminator::Return(Some(op)) => count_operand_mentions(op, &mut counts),
        }
    }
    counts
}

fn operand_mir_type(op: &Operand, var_types: &HashMap<String, MirType>) -> Option<MirType> {
    match op {
        Operand::Local(name) => var_types.get(name).cloned(),
        Operand::Const(c) => Some(match c {
            ConstValue::Bool(_) => MirType::Bool,
            ConstValue::I8(_) => MirType::I8,
            ConstValue::U8(_) => MirType::U8,
            ConstValue::I16(_) => MirType::I16,
            ConstValue::U16(_) => MirType::U16,
            ConstValue::I32(_) => MirType::I32,
            ConstValue::U32(_) => MirType::U32,
            ConstValue::I64(_) => MirType::I64,
            ConstValue::U64(_) => MirType::U64,
            ConstValue::Usize(_) => MirType::Usize,
            ConstValue::F32(_) => MirType::F32,
            ConstValue::F64(_) => MirType::F64,
            ConstValue::Str(_) => MirType::Str,
        }),
    }
}

fn is_ptr_mir_type(ty: &MirType) -> bool {
    matches!(
        ty,
        MirType::Ptr | MirType::Str | MirType::ResilientHandle(_) | MirType::MutPtr(_)
    )
}

fn is_int_mir_type(ty: &MirType) -> bool {
    matches!(
        ty,
        MirType::Bool
            | MirType::I8
            | MirType::U8
            | MirType::I16
            | MirType::U16
            | MirType::I32
            | MirType::U32
            | MirType::I64
            | MirType::U64
            | MirType::Isize
            | MirType::Usize
    )
}

fn mir_type_needs_drop(ty: &MirType, module: &MirModule) -> bool {
    let mut visited = HashSet::new();
    mir_type_needs_drop_inner(ty, module, &mut visited)
}

fn mir_type_needs_drop_inner(
    ty: &MirType,
    module: &MirModule,
    visited: &mut HashSet<String>,
) -> bool {
    match ty {
        MirType::FrozenStruct(sname) => {
            if !visited.insert(sname.clone()) {
                return false;
            }
            let drop_fn = format!("__impl_Drop_{sname}_drop");
            if module.functions.iter().any(|f| f.name == drop_fn) {
                return true;
            }
            if let Some(sdef) = module.frozen_structs.iter().find(|s| s.name == *sname) {
                return sdef
                    .fields
                    .iter()
                    .any(|f| abi_type_needs_drop(&f.ty, module, visited));
            }
            false
        }
        MirType::Enum(ename) => {
            let drop_fn = format!("__impl_Drop_{ename}_drop");
            module.functions.iter().any(|f| f.name == drop_fn)
        }
        MirType::ResilientHandle(_) => true,
        MirType::Array { elem, .. } => mir_type_needs_drop_inner(elem, module, visited),
        _ => false,
    }
}

fn abi_type_needs_drop(ty: &AbiType, module: &MirModule, visited: &mut HashSet<String>) -> bool {
    match ty {
        AbiType::FrozenStruct(sdef) => {
            if !visited.insert(sdef.name.clone()) {
                return false;
            }
            let drop_fn = format!("__impl_Drop_{}_drop", sdef.name);
            if module.functions.iter().any(|f| f.name == drop_fn) {
                return true;
            }
            sdef.fields
                .iter()
                .any(|f| abi_type_needs_drop(&f.ty, module, visited))
        }
        AbiType::Enum(edef) => {
            let drop_fn = format!("__impl_Drop_{}_drop", edef.name);
            module.functions.iter().any(|f| f.name == drop_fn)
        }
        AbiType::ResilientRef { .. } => true,
        AbiType::Array { elem, .. } => abi_type_needs_drop(elem, module, visited),
        _ => false,
    }
}

type BranchSliceBounds = (
    HashMap<String, Vec<(String, String)>>,
    HashMap<String, Vec<(String, String, u128)>>,
);

fn collect_branch_slice_bounds(
    func: &MirFunction,
    var_types: &HashMap<String, MirType>,
) -> BranchSliceBounds {
    let mut non_neg_vars: HashSet<String> = HashSet::new();
    for (name, ty) in var_types {
        if matches!(
            ty,
            MirType::U8 | MirType::U16 | MirType::U32 | MirType::U64 | MirType::Usize
        ) {
            non_neg_vars.insert(name.clone());
        }
    }
    let mut param_names: HashSet<&str> = HashSet::new();
    for p in &func.params {
        param_names.insert(p.name.as_str());
    }
    let mut signed_candidates: HashMap<String, bool> = HashMap::new();
    for bb in &func.blocks {
        for stmt in &bb.statements {
            if let Statement::Assign { dst, rvalue } = stmt {
                if non_neg_vars.contains(dst) || param_names.contains(dst.as_str()) {
                    continue;
                }
                let ok = match rvalue {
                    Rvalue::Use(op) => const_int_value(op).is_some_and(|v| v >= 0),
                    Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Local(l),
                        rhs,
                    } if l == dst => const_int_value(rhs).is_some_and(|v| v >= 0),
                    _ => false,
                };
                let entry = signed_candidates.entry(dst.clone()).or_insert(true);
                if !ok {
                    *entry = false;
                }
            }
        }
    }
    for (v, ok) in signed_candidates {
        if ok {
            non_neg_vars.insert(v);
        }
    }

    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut win_out: HashMap<String, Vec<(String, String, u128)>> = HashMap::new();
    for bb in &func.blocks {
        let mut len_vars: HashMap<String, String> = HashMap::new();
        let mut add_const_vars: HashMap<String, (String, i128)> = HashMap::new();
        let mut lt_conds: HashMap<String, (String, String)> = HashMap::new();
        let mut win_conds: HashMap<String, (String, String, u128)> = HashMap::new();
        for stmt in &bb.statements {
            if let Statement::Assign { dst, rvalue } = stmt {
                match rvalue {
                    Rvalue::SliceLen(Operand::Local(slice_name)) => {
                        len_vars.insert(dst.clone(), slice_name.clone());
                    }
                    Rvalue::Cast {
                        val: Operand::Local(src_name),
                        ..
                    }
                    | Rvalue::Use(Operand::Local(src_name)) => {
                        if let Some(slice_name) = len_vars.get(src_name).cloned() {
                            len_vars.insert(dst.clone(), slice_name);
                        }
                        if let Some((b, off)) = add_const_vars.get(src_name).cloned() {
                            add_const_vars.insert(dst.clone(), (b, off));
                        } else {
                            add_const_vars.insert(dst.clone(), (src_name.clone(), 0));
                        }
                    }
                    Rvalue::Binary {
                        op: BinOp::Add,
                        lhs,
                        rhs,
                    } => {
                        if let (Operand::Local(base), Some(k)) = (lhs, const_int_value(rhs)) {
                            if let Some((rb, roff)) = add_const_vars.get(base).cloned() {
                                add_const_vars.insert(dst.clone(), (rb, roff + k));
                            } else {
                                add_const_vars.insert(dst.clone(), (base.clone(), k));
                            }
                        } else if let (Some(k), Operand::Local(base)) = (const_int_value(lhs), rhs)
                        {
                            if let Some((rb, roff)) = add_const_vars.get(base).cloned() {
                                add_const_vars.insert(dst.clone(), (rb, roff + k));
                            } else {
                                add_const_vars.insert(dst.clone(), (base.clone(), k));
                            }
                        }
                    }
                    Rvalue::Binary {
                        op: BinOp::Le,
                        lhs: Operand::Local(lhs_name),
                        rhs: Operand::Local(rhs_name),
                    } => {
                        if let Some(slice_name) = len_vars.get(rhs_name)
                            && let Some((base_var, n)) = add_const_vars.get(lhs_name)
                            && *n >= 1
                            && non_neg_vars.contains(base_var)
                        {
                            win_conds.insert(
                                dst.clone(),
                                (base_var.clone(), slice_name.clone(), *n as u128),
                            );
                        }
                    }
                    Rvalue::Binary {
                        op: BinOp::Ge,
                        lhs: Operand::Local(lhs_name),
                        rhs: Operand::Local(rhs_name),
                    } => {
                        if let Some(slice_name) = len_vars.get(lhs_name)
                            && let Some((base_var, n)) = add_const_vars.get(rhs_name)
                            && *n >= 1
                            && non_neg_vars.contains(base_var)
                        {
                            win_conds.insert(
                                dst.clone(),
                                (base_var.clone(), slice_name.clone(), *n as u128),
                            );
                        }
                    }
                    Rvalue::Binary {
                        op: BinOp::Lt,
                        lhs: Operand::Local(idx_name),
                        rhs: Operand::Local(rhs_name),
                    } => {
                        if let Some(slice_name) = len_vars.get(rhs_name) {
                            if non_neg_vars.contains(idx_name) {
                                lt_conds
                                    .insert(dst.clone(), (idx_name.clone(), slice_name.clone()));
                            } else if let Some((base_var, n)) = add_const_vars.get(idx_name)
                                && *n >= 0
                                && non_neg_vars.contains(base_var)
                            {
                                win_conds.insert(
                                    dst.clone(),
                                    (base_var.clone(), slice_name.clone(), (*n + 1) as u128),
                                );
                            }
                        }
                    }
                    Rvalue::Binary {
                        op: BinOp::Gt,
                        lhs: Operand::Local(lhs_name),
                        rhs: Operand::Local(idx_name),
                    } => {
                        if let Some(slice_name) = len_vars.get(lhs_name) {
                            if non_neg_vars.contains(idx_name) {
                                lt_conds
                                    .insert(dst.clone(), (idx_name.clone(), slice_name.clone()));
                            } else if let Some((base_var, n)) = add_const_vars.get(idx_name)
                                && *n >= 0
                                && non_neg_vars.contains(base_var)
                            {
                                win_conds.insert(
                                    dst.clone(),
                                    (base_var.clone(), slice_name.clone(), (*n + 1) as u128),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Terminator::Branch {
            cond: Operand::Local(cond_var),
            then_bb,
            ..
        } = &bb.terminator
        {
            if let Some(pair) = lt_conds.get(cond_var) {
                out.entry(then_bb.clone()).or_default().push(pair.clone());
            }
            if let Some(triple) = win_conds.get(cond_var) {
                win_out
                    .entry(then_bb.clone())
                    .or_default()
                    .push(triple.clone());
            }
        }
    }
    (out, win_out)
}
