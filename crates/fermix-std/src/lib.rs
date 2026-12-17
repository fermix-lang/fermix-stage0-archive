//! Minimal usable Fermix Standard Library & strict C23 static runtime (`libfermix_std.a`).
//!
//! Embeds:
//! - [`FERMIX_STD_HEADER`] (`runtime/fermix_std.h`)
//! - [`FERMIX_STD_SOURCE`] (`runtime/fermix_std.c`)
//! - [`FERMIX_STD_PRELUDE`] (`std/prelude.fmx`)
//!
//! Provides [`build_static_runtime`] to compile `libfermix_std.a` under strict C23
//! (`-std=c23 -O2 -Wall -Wextra -Wpedantic -Werror`) using GCC 15 (falling back to `gcc`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fermix_abi::{
    AbiType, FieldDef, FrozenStructLayout, LayoutError, PrimitiveType, StructDef, StructResilience,
    TargetAbi, compute_frozen_layout,
};

/// Embedded strict C23 runtime header (`runtime/fermix_std.h`).
pub const FERMIX_STD_HEADER: &str = include_str!("../runtime/fermix_std.h");

/// Embedded strict C23 runtime implementation (`runtime/fermix_std.c`).
pub const FERMIX_STD_SOURCE: &str = include_str!("../runtime/fermix_std.c");

/// Embedded Fermix `extern "C"` prelude declarations (`std/prelude.fmx`).
pub const FERMIX_STD_PRELUDE: &str = include_str!("../std/prelude.fmx");

/// Embedded safe RAII concurrency standard library (`std/sync.fmx`).
pub const FERMIX_STD_SYNC: &str = include_str!("../std/sync.fmx");

/// Embedded safe RAII collections standard library (`std/collections.fmx`).
pub const FERMIX_STD_COLLECTIONS: &str = include_str!("../std/collections.fmx");

/// Strict C23 compiler flags used to build `libfermix_std.a`.
pub const C23_STRICT_FLAGS: &[&str] = &[
    "-std=c23",
    "-O2",
    "-fwrapv",
    "-Wall",
    "-Wextra",
    "-Wpedantic",
    "-Werror",
];

/// Cross-platform C23 compiler command specification (`program` + optional subcommand args like `zig cc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerCommand {
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
}

/// Discovers a C23 compiler via `CC` -> `gcc` -> `clang` -> `cc` -> `zig cc` (ADR-05).
#[must_use]
pub fn find_c23_compiler_command() -> CompilerCommand {
    if let Ok(cc_env) = std::env::var("CC") {
        let parts: Vec<&str> = cc_env.split_whitespace().collect();
        if let Some((first, rest)) = parts.split_first() {
            return CompilerCommand {
                program: PathBuf::from(first),
                prefix_args: rest.iter().map(|s| (*s).to_string()).collect(),
            };
        }
    }
    for (prog, prefix) in [
        ("gcc", &[][..]),
        ("clang", &[][..]),
        ("cc", &[][..]),
        ("zig", &["cc"][..]),
    ] {
        if Command::new(prog)
            .args(prefix)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return CompilerCommand {
                program: PathBuf::from(prog),
                prefix_args: prefix.iter().map(|s| (*s).to_string()).collect(),
            };
        }
    }
    CompilerCommand {
        program: PathBuf::from("gcc"),
        prefix_args: Vec::new(),
    }
}

/// Returns the preferred C23 compiler executable path (`CC` > `gcc` > `clang` > `cc` > `zig`).
#[must_use]
pub fn find_c23_compiler() -> PathBuf {
    find_c23_compiler_command().program
}

/// Discovers a static archiver via `AR` -> `ar` -> `llvm-ar` -> `zig ar`.
#[must_use]
pub fn find_archiver_command() -> CompilerCommand {
    if let Ok(ar_env) = std::env::var("AR") {
        let parts: Vec<&str> = ar_env.split_whitespace().collect();
        if let Some((first, rest)) = parts.split_first() {
            return CompilerCommand {
                program: PathBuf::from(first),
                prefix_args: rest.iter().map(|s| (*s).to_string()).collect(),
            };
        }
    }
    for (prog, prefix) in [("ar", &[][..]), ("llvm-ar", &[][..]), ("zig", &["ar"][..])] {
        if Command::new(prog)
            .args(prefix)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return CompilerCommand {
                program: PathBuf::from(prog),
                prefix_args: prefix.iter().map(|s| (*s).to_string()).collect(),
            };
        }
    }
    CompilerCommand {
        program: PathBuf::from("ar"),
        prefix_args: Vec::new(),
    }
}

/// Configures optional compiler environment variables (no-op when using system `PATH`).
pub fn configure_compiler_env(_cmd: &mut Command, _compiler: &Path) {}

/// Writes `fermix_std.h` and `fermix_std.c` into `out_dir` and compiles them into
/// `libfermix_std.a` under strict C23 flags using a cross-platform C23 toolchain.
///
/// # Errors
/// Returns a descriptive error string if filesystem I/O, compilation, or archiving fails.
pub fn build_static_runtime(out_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("failed to create out_dir `{}`: {e}", out_dir.display()))?;

    let header_path = out_dir.join("fermix_std.h");
    let source_path = out_dir.join("fermix_std.c");
    let obj_path = out_dir.join("fermix_std.o");
    let archive_path = out_dir.join("libfermix_std.a");

    fs::write(&header_path, FERMIX_STD_HEADER)
        .map_err(|e| format!("failed to write `{}`: {e}", header_path.display()))?;
    fs::write(&source_path, FERMIX_STD_SOURCE)
        .map_err(|e| format!("failed to write `{}`: {e}", source_path.display()))?;

    let compiler = find_c23_compiler_command();
    let mut cc = Command::new(&compiler.program);
    configure_compiler_env(&mut cc, &compiler.program);
    cc.args(&compiler.prefix_args).args(C23_STRICT_FLAGS);
    #[cfg(not(target_os = "windows"))]
    cc.arg("-fPIC");
    cc.arg("-I")
        .arg(out_dir)
        .arg("-c")
        .arg(&source_path)
        .arg("-o")
        .arg(&obj_path);

    let cc_out = cc
        .output()
        .map_err(|e| format!("failed to invoke `{}`: {e}", compiler.program.display()))?;

    if !cc_out.status.success() {
        let stderr = String::from_utf8_lossy(&cc_out.stderr);
        let stdout = String::from_utf8_lossy(&cc_out.stdout);
        return Err(format!(
            "C23 compilation of fermix_std.c failed with {}:\nstdout:\n{stdout}\nstderr:\n{stderr}",
            cc_out.status
        ));
    }

    if archive_path.exists() {
        fs::remove_file(&archive_path)
            .map_err(|e| format!("failed to remove stale `{}`: {e}", archive_path.display()))?;
    }

    let archiver = find_archiver_command();
    let ar_out = Command::new(&archiver.program)
        .args(&archiver.prefix_args)
        .arg("rcs")
        .arg(&archive_path)
        .arg(&obj_path)
        .output()
        .map_err(|e| format!("failed to invoke `{}`: {e}", archiver.program.display()))?;

    if !ar_out.status.success() {
        let stderr = String::from_utf8_lossy(&ar_out.stderr);
        return Err(format!(
            "archiving libfermix_std.a failed with {}:\n{stderr}",
            ar_out.status
        ));
    }

    Ok(archive_path)
}

/// Computes the deterministic `fermix-abi` frozen layout for `FermixHandle`.
///
/// # Errors
/// Returns [`LayoutError`] if layout calculation fails.
pub fn fermix_handle_abi_layout(target: &TargetAbi) -> Result<FrozenStructLayout, LayoutError> {
    let def = StructDef {
        module: "std".to_string(),
        name: "FermixHandle".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("index", AbiType::Primitive(PrimitiveType::U32)),
            FieldDef::public("gen", AbiType::Primitive(PrimitiveType::U32)),
        ],
    };
    compute_frozen_layout(&def, target)
}

/// Computes the deterministic `fermix-abi` frozen layout for pointer+len+cap buffers
/// (`FermixVecI64`, `FermixVecF64`, `FermixStr`, `FermixUninitBuf`).
///
/// # Errors
/// Returns [`LayoutError`] if layout calculation fails.
pub fn fermix_buffer_abi_layout(
    name: &str,
    target: &TargetAbi,
) -> Result<FrozenStructLayout, LayoutError> {
    let def = StructDef {
        module: "std".to_string(),
        name: name.to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("data", AbiType::Ptr),
            FieldDef::public("len", AbiType::Primitive(PrimitiveType::Usize)),
            FieldDef::public("cap", AbiType::Primitive(PrimitiveType::Usize)),
        ],
    };
    compute_frozen_layout(&def, target)
}
