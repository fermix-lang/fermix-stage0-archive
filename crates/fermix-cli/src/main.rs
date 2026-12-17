//! Unified compiler driver and CLI (`fermix`) for the Fermix systems programming language.

mod emit_lean;
mod lower_hir;
mod lower_mir;
mod module_loader;

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use fermix_abi::{
    AbiFunction, AbiModule, AbiParam, AbiParamMode, AbiType, AbiVersion, EnumDef, EnumLayout,
    EnumVariantDef, FieldDef, FieldVisibility, FrozenStructLayout, PrimitiveType, StructDef,
    StructResilience, TargetAbi, compute_enum_layout, compute_frozen_layout,
};
use fermix_check::{check_extended_module_v02, check_generic_definitions};
use fermix_codegen::{
    Backend, C23Backend, CStandard, CodegenOptions, CodegenProfile, CompileOptions, Linkage,
};
use fermix_codegen_x86::X86_64Backend;
use fermix_comptime::{
    ComptimeConfig, ComptimeEngine, expand_soa_struct_named, monomorphize_module,
};
use fermix_ffi_c::{CHeaderConfig, CHeaderStandard, export_abi_module_c_header, import_c_header};
use fermix_ffi_rust::{RustBindgenConfig, generate_rust_bindings_from_abi_module};
use fermix_pkg::{
    BuildCache, CacheKeyInput, LspServer, Manifest, format_fermix_source, platform_artifact_ext,
    resolve_entry,
};
use fermix_std::build_static_runtime;
use fermix_syntax::ast as a;
use fermix_syntax::parse_named;

const VERSION: &str = "fermix 0.2.0 (Stage-0 Rust bootstrap)";

fn usage() -> &'static str {
    "Usage:
  fermix check [--json] <file.fmx|fermix.toml>    Parse and run ownership/capability/contract checks
  fermix emit [--lib] [--profile=hosted|freestanding|verify|audit] [--freestanding] [--c-std=c23|c99|c89] <in.fmx> <out>
                                            Emit C source (or `<prefix>.h` + `<prefix>.c` with `--lib`, or `.lean` with `--profile=verify`)
  fermix emit-lean <in.fmx> <out.lean>      Export standalone Lean 4 (`fmx-lean-v1`) proof obligations and data models
  fermix build <file.fmx|fermix.toml> [-o <out>] [--release] [--lib] [--std] [--emit-c] [--profile=hosted|freestanding|audit] [--freestanding] [--c-std=c23|c99|c89] [-L <dir>] [-l <lib>]
                                            Compile a .fmx file or project to a native binary or .so
  fermix run [--release] [--std] <file.fmx|fermix.toml> [-L <dir>] [-l <lib>]
                                            Compile and immediately execute a .fmx file or project
  fermix test <file.fmx|fermix.toml> [--std] [-L <dir>] [-l <lib>]
                                            Compile and run all `test_*` functions via built-in test runner
  fermix fmt [--check] <file.fmx>              Format a .fmx source file deterministically
  fermix import-c <header.h> [-o <out.fmx>]    Import a C11/C23 header into Fermix `extern \"C\"` bindings
  fermix export-h <file.fmx> [-o <out.h>] [--profile=hosted|freestanding] [--freestanding] [--c-std=c23|c99|c89]
                                            Export frozen/resilient structs and `export \"C\"` fns to C/C++ .h
  fermix bindgen-rust <file.fmx> [-o <out.rs>] Generate zero-`unsafe` caller Rust bindings for a .fmx module
  fermix cache [status|gc [--max-mb N]|clean]  Inspect or prune the global content-addressed cache
  fermix lsp                                   Start the Fermix LSP server over stdio
  fermix --version                             Show compiler version"
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("{}", usage());
        return ExitCode::from(2);
    }

    match args[0].as_str() {
        "--version" | "-V" => {
            println!("{VERSION}");
            ExitCode::SUCCESS
        }
        "--help" | "-h" => {
            println!("{}", usage());
            ExitCode::SUCCESS
        }
        "check" => cmd_check(&args[1..]),
        "emit" => cmd_emit(&args[1..]),
        "emit-lean" => cmd_emit_lean(&args[1..]),
        "build" => cmd_build(&args[1..], false, false),
        "run" => cmd_build(&args[1..], true, false),
        "test" => cmd_build(&args[1..], true, true),
        "fmt" => cmd_fmt(&args[1..]),
        "import-c" => cmd_import_c(&args[1..]),
        "export-h" => cmd_export_h(&args[1..]),
        "bindgen-rust" => cmd_bindgen_rust(&args[1..]),
        "cache" => cmd_cache(&args[1..]),
        "lsp" => cmd_lsp(),
        other => {
            eprintln!("error: unknown subcommand `{other}`\n\n{}", usage());
            ExitCode::from(2)
        }
    }
}

struct ResolvedInput {
    entry_path: PathBuf,
    manifest: Option<Manifest>,
}

fn resolve_cli_input(raw: &str) -> Result<ResolvedInput, String> {
    let path = PathBuf::from(raw);
    if path.is_dir() {
        let manifest_path = path.join("fermix.toml");
        if manifest_path.exists() {
            let manifest = Manifest::from_file(&manifest_path)
                .map_err(|e| format!("failed to load `{}`: {e}", manifest_path.display()))?;
            let entry_path = path.join(&manifest.package.entry);
            return Ok(ResolvedInput {
                entry_path,
                manifest: Some(manifest),
            });
        }
        return Err(format!("directory `{raw}` does not contain `fermix.toml`"));
    }

    if path.file_name().and_then(|s| s.to_str()) == Some("fermix.toml") {
        let manifest = Manifest::from_file(&path)
            .map_err(|e| format!("failed to load `{}`: {e}", path.display()))?;
        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let entry_path = base_dir.join(&manifest.package.entry);
        return Ok(ResolvedInput {
            entry_path,
            manifest: Some(manifest),
        });
    }

    Ok(ResolvedInput {
        entry_path: path,
        manifest: None,
    })
}

fn populate_trusted_std_meta(
    v02_meta: &mut fermix_check::V02ModuleMeta,
    item_origins: &std::collections::HashMap<String, String>,
) {
    for (item_name, mod_name) in item_origins {
        if mod_name == "std" || mod_name.starts_with("std.") {
            v02_meta.trusted_std_fns.insert(item_name.clone());
            v02_meta.trusted_std_types.insert(item_name.clone());
        }
    }
}

fn load_and_resolve_module(
    entry_path: &Path,
    json_mode: bool,
) -> Result<
    (
        fermix_syntax::SourceFile,
        String,
        a::ModuleFile,
        std::collections::HashMap<String, String>,
    ),
    ExitCode,
> {
    let path_str = entry_path.to_string_lossy().to_string();
    let source = match fs::read_to_string(entry_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read `{path_str}`: {e}");
            return Err(ExitCode::FAILURE);
        }
    };

    let parsed = parse_named(&path_str, &source);
    if parsed.has_errors() {
        if json_mode {
            println!("{}", parsed.render_diagnostics_json());
        } else {
            eprint!("{}", parsed.render_diagnostics_human());
        }
        return Err(ExitCode::FAILURE);
    }

    if parsed.module.imports.is_empty() {
        return Ok((
            parsed.source,
            source,
            parsed.module,
            std::collections::HashMap::new(),
        ));
    }

    if module_loader::has_string_imports(&parsed.module) {
        return match module_loader::load_program(entry_path) {
            Ok(loaded) => Ok((
                parsed.source,
                source,
                loaded.unified_module,
                loaded.item_origins,
            )),
            Err(e) => {
                eprintln!("error: module resolution failed: {e}");
                Err(ExitCode::FAILURE)
            }
        };
    }

    match resolve_entry(entry_path) {
        Ok(program) => Ok((
            parsed.source,
            source,
            program.unified_module,
            std::collections::HashMap::new(),
        )),
        Err(pkg_err) => match module_loader::load_program(entry_path) {
            Ok(loaded) => Ok((
                parsed.source,
                source,
                loaded.unified_module,
                loaded.item_origins,
            )),
            Err(_) => {
                eprintln!("error: module resolution failed: {pkg_err}");
                Err(ExitCode::FAILURE)
            }
        },
    }
}

fn cmd_check(args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut input: Option<&str> = None;

    for arg in args {
        if arg == "--json" {
            json_mode = true;
        } else if input.is_none() {
            input = Some(arg.as_str());
        } else {
            eprintln!("error: unexpected argument `{arg}`");
            return ExitCode::from(2);
        }
    }

    let Some(raw) = input else {
        eprintln!(
            "error: missing input `.fmx` file or `fermix.toml`\n\n{}",
            usage()
        );
        return ExitCode::from(2);
    };

    let resolved = match resolve_cli_input(raw) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let (source_file, source, mut module_ast, item_origins) =
        match load_and_resolve_module(&resolved.entry_path, json_mode) {
            Ok(v) => v,
            Err(code) => return code,
        };

    // ADR-02: Definition-site generic bound verification BEFORE monomorphization.
    let generic_input = lower_hir::lower_generic_check_input(&source_file, &module_ast);
    let generic_report = check_generic_definitions(&generic_input);
    if !generic_report.is_ok() {
        if json_mode {
            println!("{}", generic_report.render_json());
        } else {
            eprint!("{}", generic_report.render_human(Some(&source)));
        }
        return ExitCode::FAILURE;
    }

    if let Ok(mono) = monomorphize_module(&module_ast) {
        module_ast = mono;
    }

    let (ext_mod, mut v02_meta) =
        lower_hir::lower_module_to_extended_hir_v02(&source_file, &module_ast);
    populate_trusted_std_meta(&mut v02_meta, &item_origins);
    let report = check_extended_module_v02(&ext_mod, &v02_meta);
    if json_mode {
        println!("{}", report.render_json());
    } else {
        print!("{}", report.render_human(Some(&source)));
    }

    if report.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn parse_profile_str(val: &str) -> Result<CodegenProfile, String> {
    match val {
        "hosted" => Ok(CodegenProfile::Hosted),
        "freestanding" => Ok(CodegenProfile::Freestanding),
        "audit" => Ok(CodegenProfile::Audit),
        other => Err(format!(
            "unknown `--profile` value `{other}` (expected `hosted`, `freestanding`, or `audit`)"
        )),
    }
}

fn cmd_emit_lean(args: &[String]) -> ExitCode {
    if args.len() < 2 {
        eprintln!(
            "error: `emit-lean` requires `<in.fmx>` and `<out.lean>`\n\n{}",
            usage()
        );
        return ExitCode::from(2);
    }
    let mut forwarded = vec!["--profile=verify".to_string()];
    forwarded.extend_from_slice(args);
    cmd_emit(&forwarded)
}

fn parse_c_std_str(val: &str) -> Result<CStandard, String> {
    match val {
        "c23" => Ok(CStandard::C23),
        "c99" => Ok(CStandard::C99),
        "c89" => Ok(CStandard::C89),
        other => Err(format!(
            "unknown `--c-std` value `{other}` (expected `c23`, `c99`, or `c89`)"
        )),
    }
}

fn c_std_to_header_std(c_std: CStandard) -> CHeaderStandard {
    match c_std {
        CStandard::C23 => CHeaderStandard::C23,
        CStandard::C99 => CHeaderStandard::C99,
        CStandard::C89 => CHeaderStandard::C89,
    }
}

fn cmd_emit(args: &[String]) -> ExitCode {
    let mut lib_mode = false;
    let mut verify_mode = false;
    let mut profile = CodegenProfile::Hosted;
    let mut c_std = CStandard::C23;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--lib" {
            lib_mode = true;
            i += 1;
        } else if arg == "--freestanding" {
            profile = CodegenProfile::Freestanding;
            i += 1;
        } else if let Some(val) = arg.strip_prefix("--profile=") {
            if val == "verify" {
                verify_mode = true;
            } else {
                match parse_profile_str(val) {
                    Ok(p) => profile = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
            }
            i += 1;
        } else if arg == "--profile" {
            if i + 1 >= args.len() {
                eprintln!(
                    "error: `--profile` requires `hosted`, `freestanding`, `verify`, or `audit`"
                );
                return ExitCode::from(2);
            }
            let val = args[i + 1].as_str();
            if val == "verify" {
                verify_mode = true;
            } else {
                match parse_profile_str(val) {
                    Ok(p) => profile = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
            }
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--c-std=") {
            match parse_c_std_str(val) {
                Ok(s) => c_std = s,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::from(2);
                }
            }
            i += 1;
        } else if arg == "--c-std" {
            if i + 1 >= args.len() {
                eprintln!("error: `--c-std` requires `c23`, `c99`, or `c89`");
                return ExitCode::from(2);
            }
            match parse_c_std_str(&args[i + 1]) {
                Ok(s) => c_std = s,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::from(2);
                }
            }
            i += 2;
        } else {
            positionals.push(arg.to_string());
            i += 1;
        }
    }

    if positionals.len() < 2 {
        eprintln!(
            "error: `emit` requires `<in.fmx>` and `<out>`\n\n{}",
            usage()
        );
        return ExitCode::from(2);
    }
    let in_raw = &positionals[0];
    let out_raw = &positionals[1];

    let resolved = match resolve_cli_input(in_raw) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (source_file, source, mut module_ast, item_origins) =
        match load_and_resolve_module(&resolved.entry_path, false) {
            Ok(v) => v,
            Err(code) => return code,
        };

    let generic_input = lower_hir::lower_generic_check_input(&source_file, &module_ast);
    let generic_report = check_generic_definitions(&generic_input);
    if !generic_report.is_ok() {
        eprint!("{}", generic_report.render_human(Some(&source)));
        return ExitCode::FAILURE;
    }

    module_ast = match monomorphize_module(&module_ast) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: generic monomorphization failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut comptime = ComptimeEngine::new(ComptimeConfig::default());
    if let Err(e) = comptime.fold_module(&module_ast) {
        eprintln!("error: comptime evaluation failed: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = expand_soa_type_aliases(&mut module_ast) {
        eprintln!("error: comptime SoA expansion failed: {e}");
        return ExitCode::FAILURE;
    }

    let (ext_mod, mut v02_meta) =
        lower_hir::lower_module_to_extended_hir_v02(&source_file, &module_ast);
    populate_trusted_std_meta(&mut v02_meta, &item_origins);
    let report = check_extended_module_v02(&ext_mod, &v02_meta);
    if !report.is_ok() {
        eprint!("{}", report.render_human(Some(&source)));
        return ExitCode::FAILURE;
    }

    if verify_mode {
        let target = TargetAbi::host();
        let abi_module =
            match extract_abi_module(&resolved.entry_path, &module_ast, &item_origins, &target) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
        let lean_src = emit_lean::emit_lean_module(&source_file, &module_ast, &abi_module);
        if let Err(e) = fs::write(out_raw, &lean_src) {
            eprintln!("error: cannot write `{out_raw}`: {e}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    let mir_mod = match lower_mir::lower_module_to_mir_with_audit(
        &source_file,
        &module_ast,
        &report,
        profile == CodegenProfile::Audit,
    ) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: MIR lowering failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let cg_opts = CodegenOptions {
        profile,
        c_std,
        ..CodegenOptions::default()
    };
    let unit = match C23Backend::new().emit_module(&mir_mod, &cg_opts) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("error: C codegen failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if lib_mode {
        let target = TargetAbi::host();
        let abi_module =
            match extract_abi_module(&resolved.entry_path, &module_ast, &item_origins, &target) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
        let config = CHeaderConfig::new(&abi_module.module_name, target)
            .with_c_std(c_std_to_header_std(c_std))
            .with_freestanding(profile == CodegenProfile::Freestanding);
        let mut exported = match export_abi_module_c_header(&config, &abi_module) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("error: C header export failed: {e}");
                return ExitCode::FAILURE;
            }
        };
        inject_static_budget_header_metadata(&module_ast, &mut exported.header_source);
        let h_path = format!("{out_raw}.h");
        let c_path = format!("{out_raw}.c");
        if let Err(e) = fs::write(&h_path, &exported.header_source) {
            eprintln!("error: cannot write `{h_path}`: {e}");
            return ExitCode::FAILURE;
        }
        if let Err(e) = fs::write(&c_path, &unit.source_code) {
            eprintln!("error: cannot write `{c_path}`: {e}");
            return ExitCode::FAILURE;
        }
    } else if let Err(e) = fs::write(out_raw, &unit.source_code) {
        eprintln!("error: cannot write `{out_raw}`: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn cmd_build(args: &[String], run_after: bool, test_mode: bool) -> ExitCode {
    let mut input: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut emit_c = false;
    let mut release = false;
    let mut shared_lib = false;
    let mut link_std = false;
    let mut use_cache = true;
    let mut backend_name = "c23".to_string();
    let mut link_libs: Vec<String> = Vec::new();
    let mut link_search: Vec<PathBuf> = Vec::new();
    let mut profile = CodegenProfile::Hosted;
    let mut c_std = CStandard::C23;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `-o` requires an output path");
                    return ExitCode::from(2);
                }
                output = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--emit-c" => {
                emit_c = true;
                i += 1;
            }
            "--release" => {
                release = true;
                i += 1;
            }
            "--lib" => {
                shared_lib = true;
                i += 1;
            }
            "--std" => {
                link_std = true;
                i += 1;
            }
            "--no-cache" => {
                use_cache = false;
                i += 1;
            }
            "--freestanding" => {
                profile = CodegenProfile::Freestanding;
                i += 1;
            }
            "--profile" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--profile` requires `hosted` or `freestanding`");
                    return ExitCode::from(2);
                }
                match parse_profile_str(&args[i + 1]) {
                    Ok(p) => profile = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            arg if arg.starts_with("--profile=") => {
                let val = &arg["--profile=".len()..];
                match parse_profile_str(val) {
                    Ok(p) => profile = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            "--c-std" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--c-std` requires `c23`, `c99`, or `c89`");
                    return ExitCode::from(2);
                }
                match parse_c_std_str(&args[i + 1]) {
                    Ok(s) => c_std = s,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            arg if arg.starts_with("--c-std=") => {
                let val = &arg["--c-std=".len()..];
                match parse_c_std_str(val) {
                    Ok(s) => c_std = s,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            "--backend" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--backend` requires `c23` or `x86_64`");
                    return ExitCode::from(2);
                }
                backend_name = args[i + 1].clone();
                i += 2;
            }
            "-l" | "--link" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `{}` requires a library name", args[i]);
                    return ExitCode::from(2);
                }
                link_libs.push(args[i + 1].clone());
                i += 2;
            }
            "-L" | "--lib-path" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `{}` requires a directory path", args[i]);
                    return ExitCode::from(2);
                }
                link_search.push(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            arg if arg.starts_with("-l") && arg.len() > 2 => {
                link_libs.push(arg[2..].to_string());
                i += 1;
            }
            arg if arg.starts_with("-L") && arg.len() > 2 => {
                link_search.push(PathBuf::from(&arg[2..]));
                i += 1;
            }
            arg => {
                if input.is_none() {
                    input = Some(arg.to_string());
                } else {
                    eprintln!("error: unexpected argument `{arg}`");
                    return ExitCode::from(2);
                }
                i += 1;
            }
        }
    }

    let Some(raw) = input else {
        eprintln!(
            "error: missing input `.fmx` file or `fermix.toml`\n\n{}",
            usage()
        );
        return ExitCode::from(2);
    };

    let resolved = match resolve_cli_input(&raw) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(ref manifest) = resolved.manifest {
        if manifest.build.release {
            release = true;
        }
        if manifest.build.lib && !test_mode {
            shared_lib = true;
        }
        let manifest_dir = resolved
            .entry_path
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or_else(|| Path::new("."));
        for dir in &manifest.ffi.link_search {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                link_search.push(p);
            } else {
                link_search.push(manifest_dir.join(p));
            }
        }
        for lib in &manifest.ffi.link_libs {
            if !link_libs.contains(lib) {
                link_libs.push(lib.clone());
            }
        }
    }

    let path = resolved.entry_path.to_string_lossy().to_string();
    let (source_file, source, mut module_ast, item_origins) =
        match load_and_resolve_module(&resolved.entry_path, false) {
            Ok(v) => v,
            Err(code) => return code,
        };

    // ADR-02: Definition-site generic bound verification BEFORE monomorphization.
    let generic_input = lower_hir::lower_generic_check_input(&source_file, &module_ast);
    let generic_report = check_generic_definitions(&generic_input);
    if !generic_report.is_ok() {
        eprint!("{}", generic_report.render_human(Some(&source)));
        return ExitCode::FAILURE;
    }

    module_ast = match monomorphize_module(&module_ast) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: generic monomorphization failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut comptime = ComptimeEngine::new(ComptimeConfig::default());
    if let Err(e) = comptime.fold_module(&module_ast) {
        eprintln!("error: comptime evaluation failed: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = expand_soa_type_aliases(&mut module_ast) {
        eprintln!("error: comptime SoA expansion failed: {e}");
        return ExitCode::FAILURE;
    }

    let (ext_mod, mut v02_meta) =
        lower_hir::lower_module_to_extended_hir_v02(&source_file, &module_ast);
    populate_trusted_std_meta(&mut v02_meta, &item_origins);
    let report = check_extended_module_v02(&ext_mod, &v02_meta);
    if !report.is_ok() {
        eprint!("{}", report.render_human(Some(&source)));
        return ExitCode::FAILURE;
    }

    let mut mir_mod = match lower_mir::lower_module_to_mir_with_audit(
        &source_file,
        &module_ast,
        &report,
        profile == CodegenProfile::Audit,
    ) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: MIR lowering failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if test_mode {
        for func in &mut mir_mod.functions {
            if func.name.starts_with("test_") && func.params.is_empty() {
                func.linkage = Linkage::Test;
            }
        }
    }

    let use_x86 = match backend_name.as_str() {
        "c23" => false,
        "x86_64" | "x86" | "asm" => true,
        other => {
            eprintln!("error: unknown backend `{other}` (expected `c23` or `x86_64`)");
            return ExitCode::from(2);
        }
    };
    let cg_opts = CodegenOptions {
        test_harness: test_mode,
        profile,
        c_std,
        ..CodegenOptions::default()
    };
    let unit = if use_x86 {
        match X86_64Backend::new().emit_module(&mir_mod, &cg_opts) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("error: x86_64 codegen failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match C23Backend::new().emit_module(&mir_mod, &cg_opts) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("error: c23 codegen failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    };

    if emit_c {
        println!("{}", unit.source_code);
        return ExitCode::SUCCESS;
    }

    let cache = BuildCache::open_default();

    if link_std {
        let std_dir = if use_cache {
            cache.runtime_dir(VERSION)
        } else {
            env::temp_dir().join("fermix_std_runtime")
        };
        let need_build = !use_cache || !std_dir.join("libfermix_std.a").is_file();
        if need_build && let Err(e) = build_static_runtime(&std_dir) {
            eprintln!("error: failed to build fermix-std runtime: {e}");
            return ExitCode::FAILURE;
        }
        link_search.push(std_dir);
        if !link_libs.iter().any(|l| l == "fermix_std") {
            link_libs.push("fermix_std".to_string());
        }
    }

    let out_path = output.unwrap_or_else(|| {
        let stem = Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("fermix_out");
        if run_after {
            env::temp_dir().join(format!("fermix_run_{stem}_{}", std::process::id()))
        } else {
            PathBuf::from(stem)
        }
    });

    let cache_ext = platform_artifact_ext(shared_lib);
    let cache_key = BuildCache::compute_key(&CacheKeyInput {
        compiler_version: VERSION,
        backend: &backend_name,
        release,
        shared_lib,
        test_mode,
        link_std,
        link_libs: &link_libs,
        link_search: &link_search,
        generated_source: &unit.source_code,
    });

    if use_cache && let Some(cached_path) = cache.get(&cache_key, cache_ext) {
        if !run_after {
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = fs::create_dir_all(parent);
            }
            if let Err(e) = fs::copy(&cached_path, &out_path) {
                eprintln!(
                    "error: failed to copy cached artifact to `{}`: {e}",
                    out_path.display()
                );
                return ExitCode::FAILURE;
            }
            println!(
                "compiled `{}` -> `{}` (cached {})",
                path,
                out_path.display(),
                &cache_key[..12]
            );
            return ExitCode::SUCCESS;
        }
        let status = match Command::new(&cached_path).status() {
            Ok(s) => s,
            Err(e) => {
                eprintln!(
                    "error: failed to execute cached `{}`: {e}",
                    cached_path.display()
                );
                return ExitCode::FAILURE;
            }
        };
        return match status.code() {
            Some(0) => ExitCode::SUCCESS,
            Some(code) => ExitCode::from(code as u8),
            None => ExitCode::FAILURE,
        };
    }

    let mut compile_opts = if shared_lib {
        CompileOptions::shared_library(&out_path)
    } else {
        CompileOptions::executable(&out_path)
    };
    if release {
        compile_opts.opt_level = 3;
        compile_opts.native_cpu = true;
        compile_opts.lto = true;
    }
    compile_opts.link_libs = link_libs;
    compile_opts.link_search = link_search;
    let artifact = if use_x86 {
        match X86_64Backend::new().compile_artifact(&unit, &compile_opts) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("error: x86_64 native compilation failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match C23Backend::new().compile_artifact(&unit, &compile_opts) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("error: native compilation failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    };

    if use_cache {
        let _ = cache.put(&cache_key, cache_ext, &artifact.path);
    }

    if !run_after {
        println!(
            "compiled `{}` -> `{}` ({} {})",
            path,
            artifact.path.display(),
            artifact.compiler_used,
            artifact.standard_flag
        );
        return ExitCode::SUCCESS;
    }

    let status = match Command::new(&artifact.path).status() {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "error: failed to execute `{}`: {e}",
                artifact.path.display()
            );
            return ExitCode::FAILURE;
        }
    };

    let _ = fs::remove_file(&artifact.path);
    match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(code as u8),
        None => ExitCode::FAILURE,
    }
}

fn cmd_fmt(args: &[String]) -> ExitCode {
    let mut check_only = false;
    let mut input: Option<&str> = None;

    for arg in args {
        if arg == "--check" {
            check_only = true;
        } else if input.is_none() {
            input = Some(arg.as_str());
        } else {
            eprintln!("error: unexpected argument `{arg}`");
            return ExitCode::from(2);
        }
    }

    let Some(path) = input else {
        eprintln!("error: missing input `.fmx` file\n\n{}", usage());
        return ExitCode::from(2);
    };

    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read `{path}`: {e}");
            return ExitCode::FAILURE;
        }
    };

    let formatted = match format_fermix_source(&source) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error: formatting failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if check_only {
        if formatted == source {
            println!("formatted: `{path}` is clean");
            return ExitCode::SUCCESS;
        }
        eprintln!("diff: `{path}` needs formatting");
        return ExitCode::FAILURE;
    }

    if let Err(e) = fs::write(path, &formatted) {
        eprintln!("error: cannot write `{path}`: {e}");
        return ExitCode::FAILURE;
    }
    println!("formatted `{path}`");
    ExitCode::SUCCESS
}

fn parse_io_args<'a>(args: &'a [String]) -> Result<(&'a str, Option<&'a str>), ExitCode> {
    let mut input: Option<&'a str> = None;
    let mut output: Option<&'a str> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `-o` requires an output path");
                    return Err(ExitCode::from(2));
                }
                output = Some(args[i + 1].as_str());
                i += 2;
            }
            arg => {
                if input.is_none() {
                    input = Some(arg);
                } else {
                    eprintln!("error: unexpected argument `{arg}`");
                    return Err(ExitCode::from(2));
                }
                i += 1;
            }
        }
    }

    match input {
        Some(inp) => Ok((inp, output)),
        None => {
            eprintln!("error: missing input file\n\n{}", usage());
            Err(ExitCode::from(2))
        }
    }
}

fn cmd_import_c(args: &[String]) -> ExitCode {
    let (header_path, output) = match parse_io_args(args) {
        Ok(v) => v,
        Err(code) => return code,
    };

    let header_src = match fs::read_to_string(header_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read `{header_path}`: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mod_name = Path::new(header_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("c_bindings");
    let imported = import_c_header(mod_name, &header_src);
    for diag in &imported.module.diagnostics {
        eprintln!("warning: line {}: {}", diag.line, diag.message);
    }

    if let Some(out_path) = output {
        if let Err(e) = fs::write(out_path, &imported.fermix_source) {
            eprintln!("error: cannot write `{out_path}`: {e}");
            return ExitCode::FAILURE;
        }
        println!("imported `{header_path}` -> `{out_path}`");
    } else {
        print!("{}", imported.fermix_source);
    }
    ExitCode::SUCCESS
}

fn ast_type_to_abi(
    ty: &a::TypeExpr,
    module_name: &str,
    frozen_layouts: &HashMap<String, FrozenStructLayout>,
    enum_layouts: &HashMap<String, EnumLayout>,
    resilient_names: &HashSet<String>,
) -> Result<AbiType, String> {
    match &ty.kind {
        a::TypeKind::Unit => Ok(AbiType::Primitive(PrimitiveType::Unit)),
        a::TypeKind::RawPtr { .. } => Ok(AbiType::Ptr),
        a::TypeKind::Slice { elem } => Ok(AbiType::Slice(Box::new(ast_type_to_abi(
            elem,
            module_name,
            frozen_layouts,
            enum_layouts,
            resilient_names,
        )?))),
        a::TypeKind::Array { elem, len } => {
            let n = if let a::ExprKind::Literal(a::Literal::Int(raw)) = &len.kind {
                lower_hir::parse_int_lit(raw).unwrap_or(0) as usize
            } else {
                0
            };
            Ok(AbiType::Array {
                elem: Box::new(ast_type_to_abi(
                    elem,
                    module_name,
                    frozen_layouts,
                    enum_layouts,
                    resilient_names,
                )?),
                len: n,
            })
        }
        a::TypeKind::Path(path) => {
            let last = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            match last {
                "bool" => Ok(AbiType::Primitive(PrimitiveType::Bool)),
                "i8" => Ok(AbiType::Primitive(PrimitiveType::I8)),
                "u8" => Ok(AbiType::Primitive(PrimitiveType::U8)),
                "i16" => Ok(AbiType::Primitive(PrimitiveType::I16)),
                "u16" => Ok(AbiType::Primitive(PrimitiveType::U16)),
                "i32" => Ok(AbiType::Primitive(PrimitiveType::I32)),
                "u32" => Ok(AbiType::Primitive(PrimitiveType::U32)),
                "i64" => Ok(AbiType::Primitive(PrimitiveType::I64)),
                "u64" => Ok(AbiType::Primitive(PrimitiveType::U64)),
                "isize" => Ok(AbiType::Primitive(PrimitiveType::Isize)),
                "usize" => Ok(AbiType::Primitive(PrimitiveType::Usize)),
                "f32" => Ok(AbiType::Primitive(PrimitiveType::F32)),
                "f64" => Ok(AbiType::Primitive(PrimitiveType::F64)),
                "unit" => Ok(AbiType::Primitive(PrimitiveType::Unit)),
                other => {
                    if let Some(layout) = frozen_layouts.get(other) {
                        Ok(AbiType::FrozenStruct(layout.clone()))
                    } else if let Some(elayout) = enum_layouts.get(other) {
                        Ok(AbiType::Enum(elayout.clone()))
                    } else if resilient_names.contains(other) {
                        Ok(AbiType::ResilientRef {
                            module: module_name.to_string(),
                            name: other.to_string(),
                        })
                    } else {
                        Err(format!("unsupported ABI type `{other}`"))
                    }
                }
            }
        }
        other => Err(format!("unsupported ABI type `{other:?}`")),
    }
}

/// Extracts the single canonical [`AbiModule`] SSOT from a parsed Fermix module
/// for both C header (`export-h`) and Rust binding (`bindgen-rust`) projections.
fn extract_abi_module(
    entry_path: &Path,
    module: &a::ModuleFile,
    item_origins: &HashMap<String, String>,
    target: &TargetAbi,
) -> Result<AbiModule, String> {
    let module_name = module
        .module_decl
        .as_ref()
        .map(|d| {
            d.path
                .iter()
                .map(|id| id.name.as_str())
                .collect::<Vec<_>>()
                .join("::")
        })
        .unwrap_or_else(|| {
            entry_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("fermix_mod")
                .to_string()
        });

    let mut resilient_names: HashSet<String> = HashSet::new();
    for item in &module.items {
        if let a::ItemKind::Struct(s) = &item.kind
            && s.layout == a::LayoutModifier::Resilient
        {
            resilient_names.insert(s.name.name.clone());
        }
    }

    let mut structs = Vec::new();
    let mut enums = Vec::new();
    let mut frozen_layouts: HashMap<String, FrozenStructLayout> = HashMap::new();
    let mut enum_layouts: HashMap<String, EnumLayout> = HashMap::new();

    let mut pending: Vec<usize> = module
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| match &item.kind {
            a::ItemKind::Struct(_) | a::ItemKind::Enum(_) => Some(idx),
            _ => None,
        })
        .collect();

    while !pending.is_empty() {
        let mut next_pending = Vec::new();
        let mut last_err: Option<String> = None;
        let prev_len = pending.len();

        for idx in pending {
            match &module.items[idx].kind {
                a::ItemKind::Struct(s) => {
                    let resilience = match s.layout {
                        a::LayoutModifier::Resilient => StructResilience::Resilient,
                        a::LayoutModifier::Frozen | a::LayoutModifier::Default => {
                            StructResilience::Frozen
                        }
                    };
                    let mut fields = Vec::with_capacity(s.fields.len());
                    let mut err = None;
                    for f in &s.fields {
                        match ast_type_to_abi(
                            &f.ty,
                            &module_name,
                            &frozen_layouts,
                            &enum_layouts,
                            &resilient_names,
                        ) {
                            Ok(ty) => fields.push(FieldDef {
                                name: f.name.name.clone(),
                                ty,
                                visibility: if f.is_pub {
                                    FieldVisibility::Public
                                } else {
                                    FieldVisibility::Private
                                },
                            }),
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    if let Some(e) = err {
                        last_err = Some(e);
                        next_pending.push(idx);
                        continue;
                    }
                    let def = StructDef {
                        module: module_name.clone(),
                        name: s.name.name.clone(),
                        resilience,
                        fields,
                    };
                    if resilience == StructResilience::Frozen {
                        let layout = compute_frozen_layout(&def, target).map_err(|e| {
                            format!("failed to compute layout for `{}`: {e}", s.name.name)
                        })?;
                        frozen_layouts.insert(s.name.name.clone(), layout);
                    }
                    structs.push(def);
                }
                a::ItemKind::Enum(e) => {
                    if !e.generics.is_empty() {
                        continue;
                    }
                    let mut variants = Vec::with_capacity(e.variants.len());
                    let mut err = None;
                    for (v_idx, v) in e.variants.iter().enumerate() {
                        let tag = v
                            .discriminant
                            .as_ref()
                            .and_then(|d| {
                                if let a::ExprKind::Literal(a::Literal::Int(raw)) = &d.kind {
                                    lower_hir::parse_int_lit(raw).map(|n| n as u32)
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(v_idx as u32);
                        match &v.payload {
                            a::VariantPayload::Unit => {
                                variants.push(EnumVariantDef::unit(&v.name.name, tag));
                            }
                            a::VariantPayload::Tuple(tys) => {
                                let mut abi_tys = Vec::with_capacity(tys.len());
                                for t in tys {
                                    match ast_type_to_abi(
                                        t,
                                        &module_name,
                                        &frozen_layouts,
                                        &enum_layouts,
                                        &resilient_names,
                                    ) {
                                        Ok(ty) => abi_tys.push(ty),
                                        Err(er) => {
                                            err = Some(er);
                                            break;
                                        }
                                    }
                                }
                                if err.is_some() {
                                    break;
                                }
                                variants.push(EnumVariantDef::tuple(&v.name.name, tag, abi_tys));
                            }
                            a::VariantPayload::Struct(fields) => {
                                let mut fdefs = Vec::with_capacity(fields.len());
                                for f in fields {
                                    match ast_type_to_abi(
                                        &f.ty,
                                        &module_name,
                                        &frozen_layouts,
                                        &enum_layouts,
                                        &resilient_names,
                                    ) {
                                        Ok(ty) => fdefs.push(FieldDef {
                                            name: f.name.name.clone(),
                                            ty,
                                            visibility: FieldVisibility::Public,
                                        }),
                                        Err(er) => {
                                            err = Some(er);
                                            break;
                                        }
                                    }
                                }
                                if err.is_some() {
                                    break;
                                }
                                variants.push(EnumVariantDef::struct_variant(
                                    &v.name.name,
                                    tag,
                                    fdefs,
                                ));
                            }
                        }
                    }
                    if let Some(er) = err {
                        last_err = Some(er);
                        next_pending.push(idx);
                        continue;
                    }
                    let def = EnumDef {
                        module: module_name.clone(),
                        name: e.name.name.clone(),
                        variants,
                    };
                    let layout = compute_enum_layout(&def, target).map_err(|er| {
                        format!("failed to compute layout for enum `{}`: {er}", e.name.name)
                    })?;
                    enum_layouts.insert(e.name.name.clone(), layout);
                    enums.push(def);
                }
                _ => {}
            }
        }

        if next_pending.len() == prev_len {
            return Err(last_err.unwrap_or_else(|| "cyclic or unresolved ABI type".to_string()));
        }
        pending = next_pending;
    }

    let mut functions = Vec::new();
    for item in &module.items {
        if let a::ItemKind::Fn(f) = &item.kind {
            let is_export_c = item.is_export_c();
            let is_export_abi = matches!(item.vis, a::Visibility::Export { .. }) && !is_export_c;
            let is_pub = matches!(item.vis, a::Visibility::Pub(_));
            if !is_export_c && !is_export_abi && !is_pub {
                continue;
            }
            if !is_export_c
                && item_origins
                    .get(&f.name.name)
                    .is_some_and(|origin_mod| origin_mod != &module_name)
            {
                continue;
            }
            if f.name.name == "main" || (!is_export_c && f.name.name.starts_with("test_")) {
                continue;
            }

            let mut params = Vec::with_capacity(f.params.len());
            for p in &f.params {
                let abi_ty = ast_type_to_abi(
                    &p.ty,
                    &module_name,
                    &frozen_layouts,
                    &enum_layouts,
                    &resilient_names,
                )
                .map_err(|e| format!("in `{}` parameter `{}`: {e}", f.name.name, p.name.name))?;
                let mode = match p.mode {
                    a::ParamMode::Inout => AbiParamMode::Inout,
                    a::ParamMode::Sink => AbiParamMode::Sink,
                    a::ParamMode::Let | a::ParamMode::Comptime => AbiParamMode::Let,
                };
                params.push(AbiParam::new(&p.name.name, mode, abi_ty));
            }

            let ok_ty = match &f.ret_type {
                Some(t) => ast_type_to_abi(
                    t,
                    &module_name,
                    &frozen_layouts,
                    &enum_layouts,
                    &resilient_names,
                )
                .map_err(|e| format!("in `{}` return type: {e}", f.name.name))?,
                None => AbiType::Primitive(PrimitiveType::Unit),
            };
            let ret = match &f.error_type {
                Some(et) => {
                    let err_abi = ast_type_to_abi(
                        et,
                        &module_name,
                        &frozen_layouts,
                        &enum_layouts,
                        &resilient_names,
                    )
                    .map_err(|e| format!("in `{}` error type: {e}", f.name.name))?;
                    AbiType::Result {
                        ok: Box::new(ok_ty),
                        err: Box::new(err_abi),
                    }
                }
                None => ok_ty,
            };

            functions.push(AbiFunction {
                module: module_name.clone(),
                name: f.name.name.clone(),
                is_export_c,
                is_export_abi,
                is_pub,
                params,
                ret,
                doc: None,
            });
        }
    }

    Ok(AbiModule {
        module_name,
        abi_version: AbiVersion::V1_0,
        structs,
        enums,
        functions,
    })
}

fn cmd_export_h(args: &[String]) -> ExitCode {
    let mut input: Option<&str> = None;
    let mut output: Option<&str> = None;
    let mut profile = CodegenProfile::Hosted;
    let mut c_std = CStandard::C23;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `-o` requires an output path");
                    return ExitCode::from(2);
                }
                output = Some(args[i + 1].as_str());
                i += 2;
            }
            "--freestanding" => {
                profile = CodegenProfile::Freestanding;
                i += 1;
            }
            "--profile" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--profile` requires `hosted` or `freestanding`");
                    return ExitCode::from(2);
                }
                match parse_profile_str(&args[i + 1]) {
                    Ok(p) => profile = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            arg if arg.starts_with("--profile=") => {
                match parse_profile_str(&arg["--profile=".len()..]) {
                    Ok(p) => profile = p,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            "--c-std" => {
                if i + 1 >= args.len() {
                    eprintln!("error: `--c-std` requires `c23`, `c99`, or `c89`");
                    return ExitCode::from(2);
                }
                match parse_c_std_str(&args[i + 1]) {
                    Ok(s) => c_std = s,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            arg if arg.starts_with("--c-std=") => {
                match parse_c_std_str(&arg["--c-std=".len()..]) {
                    Ok(s) => c_std = s,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 1;
            }
            arg => {
                if input.is_none() {
                    input = Some(arg);
                } else {
                    eprintln!("error: unexpected argument `{arg}`");
                    return ExitCode::from(2);
                }
                i += 1;
            }
        }
    }

    let Some(fermix_path) = input else {
        eprintln!("error: missing input file\n\n{}", usage());
        return ExitCode::from(2);
    };

    let entry_path = Path::new(fermix_path);
    let (_, _, module_ast, item_origins) = match load_and_resolve_module(entry_path, false) {
        Ok(v) => v,
        Err(code) => return code,
    };

    let target = TargetAbi::host();
    let abi_module = match extract_abi_module(entry_path, &module_ast, &item_origins, &target) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let config = CHeaderConfig::new(&abi_module.module_name, target)
        .with_c_std(c_std_to_header_std(c_std))
        .with_freestanding(profile == CodegenProfile::Freestanding);
    let mut exported = match export_abi_module_c_header(&config, &abi_module) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: C header export failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    inject_static_budget_header_metadata(&module_ast, &mut exported.header_source);

    if let Some(out_path) = output {
        if let Err(e) = fs::write(out_path, &exported.header_source) {
            eprintln!("error: cannot write `{out_path}`: {e}");
            return ExitCode::FAILURE;
        }
        println!("exported C23 header `{fermix_path}` -> `{out_path}`");
    } else {
        print!("{}", exported.header_source);
    }
    ExitCode::SUCCESS
}

fn cmd_bindgen_rust(args: &[String]) -> ExitCode {
    let (fermix_path, output) = match parse_io_args(args) {
        Ok(v) => v,
        Err(code) => return code,
    };

    let entry_path = Path::new(fermix_path);
    let (_, _, module_ast, item_origins) = match load_and_resolve_module(entry_path, false) {
        Ok(v) => v,
        Err(code) => return code,
    };

    let target = TargetAbi::host();
    let abi_module = match extract_abi_module(entry_path, &module_ast, &item_origins, &target) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let config = RustBindgenConfig {
        target,
        ..RustBindgenConfig::default()
    };
    let generated = match generate_rust_bindings_from_abi_module(&abi_module, &config) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("error: Rust bindgen failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(out_path) = output {
        if let Err(e) = fs::write(out_path, &generated.source) {
            eprintln!("error: cannot write `{out_path}`: {e}");
            return ExitCode::FAILURE;
        }
        println!("generated Rust bindings `{fermix_path}` -> `{out_path}`");
    } else {
        print!("{}", generated.source);
    }
    ExitCode::SUCCESS
}

fn cmd_cache(args: &[String]) -> ExitCode {
    let cache = BuildCache::open_default();
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" | "stats" => match cache.stats() {
            Ok(s) => {
                let used_mb = s.total_bytes as f64 / (1024.0 * 1024.0);
                let max_mb = s.max_bytes as f64 / (1024.0 * 1024.0);
                println!("cache dir: {}", s.root.display());
                println!(
                    "entries:   {} ({:.2} MiB / {:.0} MiB limit, {} bytes)",
                    s.entry_count, used_mb, max_mb, s.total_bytes
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: failed to inspect cache: {e}");
                ExitCode::FAILURE
            }
        },
        "gc" => {
            let mut max_bytes = cache.max_bytes();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--max-mb" {
                    if i + 1 >= args.len() {
                        eprintln!("error: `--max-mb` requires an integer value");
                        return ExitCode::from(2);
                    }
                    match args[i + 1].parse::<u64>() {
                        Ok(mb) => max_bytes = mb.saturating_mul(1024 * 1024),
                        Err(_) => {
                            eprintln!("error: invalid `--max-mb` value `{}`", args[i + 1]);
                            return ExitCode::from(2);
                        }
                    }
                    i += 2;
                } else {
                    eprintln!(
                        "error: unexpected argument `{}` for `fermix cache gc`",
                        args[i]
                    );
                    return ExitCode::from(2);
                }
            }
            match cache.gc(max_bytes) {
                Ok(r) => {
                    println!(
                        "cache gc: evicted {} entries ({} bytes reclaimed), {} entries remaining ({} bytes)",
                        r.evicted_entries,
                        r.reclaimed_bytes,
                        r.remaining_entries,
                        r.remaining_bytes
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: cache gc failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "clean" => match cache.clean() {
            Ok(r) => {
                println!(
                    "cache clean: removed {} entries ({} bytes reclaimed)",
                    r.evicted_entries, r.reclaimed_bytes
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: cache clean failed: {e}");
                ExitCode::FAILURE
            }
        },
        other => {
            eprintln!(
                "error: unknown cache subcommand `{other}` (expected `status`, `gc`, or `clean`)"
            );
            ExitCode::from(2)
        }
    }
}

fn cmd_lsp() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut server = LspServer::new();
    match server.run(&mut reader, &mut writer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: LSP server failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn expand_soa_type_aliases(module: &mut a::ModuleFile) -> Result<(), String> {
    let structs: HashMap<String, a::StructDecl> = module
        .items
        .iter()
        .filter_map(|it| match &it.kind {
            a::ItemKind::Struct(s) => Some((s.name.name.clone(), s.clone())),
            _ => None,
        })
        .collect();

    let mut new_items = Vec::with_capacity(module.items.len());
    for item in module.items.drain(..) {
        if let a::ItemKind::TypeAlias(ref ta) = item.kind
            && let Some(ref ty) = ta.ty
            && let a::TypeKind::Path(ref path) = ty.kind
            && path.segments.last().is_some_and(|s| s.name == "SoA")
            && path.args.len() == 2
        {
            let target_name = match &path.args[0] {
                a::TypeArg::Type(a::TypeExpr {
                    kind: a::TypeKind::Path(p),
                    ..
                }) => p
                    .segments
                    .last()
                    .map(|s| s.name.clone())
                    .unwrap_or_default(),
                _ => return Err("SoA first argument must be a struct type".to_string()),
            };
            let count = match &path.args[1] {
                a::TypeArg::ConstExpr(a::Expr {
                    kind: a::ExprKind::Literal(a::Literal::Int(raw)),
                    ..
                }) => lower_hir::parse_int_lit(raw).unwrap_or(0) as usize,
                _ => return Err("SoA second argument must be an integer constant".to_string()),
            };
            let base = structs
                .get(&target_name)
                .ok_or_else(|| format!("unknown struct `{target_name}` in SoA[...]"))?;
            let expanded =
                expand_soa_struct_named(base, &ta.name.name, count).map_err(|e| e.to_string())?;
            new_items.push(a::Item {
                attrs: item.attrs,
                vis: item.vis,
                kind: a::ItemKind::Struct(expanded),
                span: item.span,
            });
        } else {
            new_items.push(item);
        }
    }
    module.items = new_items;
    Ok(())
}

/// Computes worst-case loop upper bound (`Some(n)` when bounded, `None` when unbounded)
/// and conservative static stack-frame byte estimate for `export "C"` functions using
/// `loop(max = N)` or `@no_recursion` (`#43` P3.3), injecting metadata macros before
/// the header include guard's closing `#endif`.
fn inject_static_budget_header_metadata(module: &a::ModuleFile, header: &mut String) {
    use std::fmt::Write as _;

    let mut block = String::new();
    for item in &module.items {
        let a::ItemKind::Fn(f) = &item.kind else {
            continue;
        };
        if !item.is_export_c() {
            continue;
        }
        let Some(body) = &f.body else {
            continue;
        };
        let no_rec = item.attrs.iter().any(|at| at.name.name == "no_recursion");
        let (has_bounded, unbounded, max_iters) = analyze_block_loop_budget(body);
        if !no_rec && !has_bounded {
            continue;
        }
        let est_stack = estimate_fn_stack_bytes(f, body);
        let no_rec_i = if no_rec { 1 } else { 0 };
        if unbounded {
            writeln!(
                block,
                "/* FMX_STATIC_BUDGET({}): max_loop_iters=unbounded, est_stack_bytes={est_stack}, no_recursion={no_rec_i} */",
                f.name.name
            )
            .unwrap();
        } else {
            writeln!(
                block,
                "/* FMX_STATIC_BUDGET({}): max_loop_iters={max_iters}, est_stack_bytes={est_stack}, no_recursion={no_rec_i} */",
                f.name.name
            )
            .unwrap();
            writeln!(
                block,
                "#define FMX_MAX_LOOP_ITERS_{} {max_iters}u",
                f.name.name
            )
            .unwrap();
        }
        writeln!(
            block,
            "#define FMX_EST_STACK_BYTES_{} {est_stack}u",
            f.name.name
        )
        .unwrap();
    }
    if block.is_empty() {
        return;
    }
    let section = format!(
        "\n/* Static loop upper-bound & stack-frame budget metadata (#43 P3.3) */\n{block}\n"
    );
    if let Some(idx) = header.rfind("#endif") {
        header.insert_str(idx, &section);
    } else {
        header.push_str(&section);
    }
}

fn analyze_block_loop_budget(blk: &a::Block) -> (bool, bool, u64) {
    let mut has_bounded = false;
    let mut unbounded = false;
    let mut total: u64 = 0;
    for stmt in &blk.stmts {
        match &stmt.kind {
            a::StmtKind::Expr { expr, .. }
            | a::StmtKind::Let { value: expr, .. }
            | a::StmtKind::Var { value: expr, .. } => {
                let (hb, ub, n) = analyze_expr_loop_budget(expr);
                has_bounded |= hb;
                unbounded |= ub;
                total = total.saturating_add(n);
            }
            _ => {}
        }
    }
    if let Some(tail) = &blk.tail {
        let (hb, ub, n) = analyze_expr_loop_budget(tail);
        has_bounded |= hb;
        unbounded |= ub;
        total = total.saturating_add(n);
    }
    (has_bounded, unbounded, total)
}

fn analyze_expr_loop_budget(expr: &a::Expr) -> (bool, bool, u64) {
    match &expr.kind {
        a::ExprKind::Loop { max_iters, body } => {
            let (_, body_ub, body_n) = analyze_block_loop_budget(body);
            if let Some(m) = max_iters
                && let a::ExprKind::Literal(a::Literal::Int(raw)) = &m.kind
                && let Some(n) = lower_hir::parse_int_lit(raw)
                && n > 0
            {
                let bound = n as u64;
                let inner_factor = if body_n > 0 { body_n } else { 1 };
                (true, body_ub, bound.saturating_mul(inner_factor))
            } else {
                (false, true, 0)
            }
        }
        a::ExprKind::While { body, .. } | a::ExprKind::For { body, .. } => {
            let (hb, _, _) = analyze_block_loop_budget(body);
            (hb, true, 0)
        }
        a::ExprKind::Block(b) | a::ExprKind::Raw { body: b, .. } => analyze_block_loop_budget(b),
        a::ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            let (hb1, ub1, n1) = analyze_block_loop_budget(then_branch);
            let (hb2, ub2, n2) = else_branch
                .as_deref()
                .map(analyze_expr_loop_budget)
                .unwrap_or((false, false, 0));
            (hb1 || hb2, ub1 || ub2, n1.max(n2))
        }
        _ => (false, false, 0),
    }
}

fn estimate_type_stack_bytes(ty: &a::TypeExpr) -> u64 {
    match &ty.kind {
        a::TypeKind::Path(p) if p.segments.len() == 1 => match p.segments[0].name.as_str() {
            "bool" | "i8" | "u8" => 1,
            "i16" | "u16" => 2,
            "i32" | "u32" | "f32" => 4,
            "i64" | "u64" | "isize" | "usize" | "f64" | "str" => 8,
            _ => 16,
        },
        a::TypeKind::Array { elem, len } => {
            let esz = estimate_type_stack_bytes(elem);
            let count = match &len.kind {
                a::ExprKind::Literal(a::Literal::Int(raw)) => {
                    lower_hir::parse_int_lit(raw).unwrap_or(1).max(1) as u64
                }
                _ => 1,
            };
            esz.saturating_mul(count)
        }
        a::TypeKind::Slice { .. } => 16,
        a::TypeKind::RawPtr { .. } => 8,
        _ => 8,
    }
}

fn estimate_block_locals_bytes(blk: &a::Block) -> u64 {
    let mut sum: u64 = 0;
    for stmt in &blk.stmts {
        match &stmt.kind {
            a::StmtKind::Let { ty, value, .. } | a::StmtKind::Var { ty, value, .. } => {
                let sz = ty.as_ref().map(estimate_type_stack_bytes).unwrap_or(8);
                sum = sum.saturating_add(sz.max(8));
                sum = sum.saturating_add(estimate_expr_locals_bytes(value));
            }
            a::StmtKind::Expr { expr, .. } => {
                sum = sum.saturating_add(estimate_expr_locals_bytes(expr));
            }
            _ => {}
        }
    }
    if let Some(tail) = &blk.tail {
        sum = sum.saturating_add(estimate_expr_locals_bytes(tail));
    }
    sum
}

fn estimate_expr_locals_bytes(expr: &a::Expr) -> u64 {
    match &expr.kind {
        a::ExprKind::Block(b)
        | a::ExprKind::Loop { body: b, .. }
        | a::ExprKind::While { body: b, .. }
        | a::ExprKind::For { body: b, .. }
        | a::ExprKind::Raw { body: b, .. } => estimate_block_locals_bytes(b),
        a::ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            let a = estimate_block_locals_bytes(then_branch);
            let b = else_branch
                .as_deref()
                .map(estimate_expr_locals_bytes)
                .unwrap_or(0);
            a.max(b)
        }
        _ => 0,
    }
}

fn estimate_fn_stack_bytes(f: &a::FnDecl, body: &a::Block) -> u64 {
    // Base prologue/return-address/saved-regs frame overhead (32 bytes) + params + locals, 16-byte aligned.
    let mut bytes: u64 = 32;
    for p in &f.params {
        bytes = bytes.saturating_add(estimate_type_stack_bytes(&p.ty).max(8));
    }
    bytes = bytes.saturating_add(estimate_block_locals_bytes(body));
    (bytes + 15) & !15
}
