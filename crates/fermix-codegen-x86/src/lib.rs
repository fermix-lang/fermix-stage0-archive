#![forbid(unsafe_code)]
//! **Experimental** Native x86_64 Linux System V ABI Assembly Backend for Fermix MIR (ADR-05).
//!
//! Directly lowers [`fermix_codegen::MirModule`] into x86_64 System V ABI GNU
//! assembly (`.intel_syntax noprefix`) with DWARF `.file` / `.loc` source-level
//! line directives, assembles via `AS` / `as --64 -g`, and links native ELF
//! executables or shared libraries via `CC` / `gcc -no-pie` on Linux x86_64.
//! For cross-platform production builds, use [`fermix_codegen::C23Backend`].

pub mod emit;

use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fermix_codegen::{
    ArtifactKind, Backend, CodegenOptions, CompileOptions, CompiledArtifact, EmittedUnit, MirModule,
};

/// Errors produced by [`X86_64Backend`].
#[derive(Debug)]
pub enum X86Error {
    /// Error during MIR-to-x86_64 assembly lowering.
    Codegen(String),
    /// Filesystem or process spawning I/O error.
    Io(std::io::Error),
    /// Experimental backend invoked to assemble/link on an unsupported host OS/arch.
    UnsupportedHost(String),
    /// External GNU assembler (`as`) failed.
    AssembleFailed {
        assembler: String,
        status: Option<i32>,
        stderr: String,
    },
    /// External linker driver (`gcc`) failed.
    LinkFailed {
        linker: String,
        status: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for X86Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codegen(msg) => write!(f, "x86_64 codegen error: {msg}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::UnsupportedHost(msg) => write!(f, "unsupported experimental x86_64 host: {msg}"),
            Self::AssembleFailed {
                assembler,
                status,
                stderr,
            } => write!(
                f,
                "assembler `{assembler}` failed (exit {status:?}):\n{stderr}"
            ),
            Self::LinkFailed {
                linker,
                status,
                stderr,
            } => write!(f, "linker `{linker}` failed (exit {status:?}):\n{stderr}"),
        }
    }
}

impl std::error::Error for X86Error {}

impl From<std::io::Error> for X86Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Native x86_64 System V ABI assembly backend implementing [`fermix_codegen::Backend`].
#[derive(Debug, Default, Clone, Copy)]
pub struct X86_64Backend;

impl X86_64Backend {
    pub const fn new() -> Self {
        Self
    }

    /// Resolves the linker driver binary path via override, `CC`, or `gcc`.
    fn resolve_linker(override_path: Option<&str>) -> String {
        if let Some(p) = override_path
            && !p.trim().is_empty()
        {
            return p.to_string();
        }
        if let Ok(cc) = std::env::var("CC")
            && !cc.trim().is_empty()
        {
            return cc;
        }
        "gcc".to_string()
    }

    /// Resolves the GNU assembler via `AS` or `as`.
    fn resolve_assembler() -> String {
        if let Ok(as_env) = std::env::var("AS")
            && !as_env.trim().is_empty()
        {
            return as_env;
        }
        "as".to_string()
    }
}

impl Backend for X86_64Backend {
    type Error = X86Error;

    fn name(&self) -> &'static str {
        "x86_64-sysv-asm"
    }

    fn emit_module(
        &self,
        module: &MirModule,
        options: &CodegenOptions,
    ) -> Result<EmittedUnit, Self::Error> {
        emit::emit_x86_64_module(module, options)
    }

    fn compile_artifact(
        &self,
        unit: &EmittedUnit,
        options: &CompileOptions,
    ) -> Result<CompiledArtifact, Self::Error> {
        if !(cfg!(target_os = "linux") && cfg!(target_arch = "x86_64")) {
            return Err(X86Error::UnsupportedHost(format!(
                "experimental `x86_64-linux-sysv` backend can only assemble/link ELF binaries on Linux x86_64 (current host: {}-{}); use `--backend c23` for cross-platform builds",
                std::env::consts::OS,
                std::env::consts::ARCH
            )));
        }
        if let Some(parent) = options.output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let base_name = options
            .output_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("module");

        let mut asm_path = PathBuf::from(&options.output_path);
        asm_path.set_file_name(format!("{base_name}.fmx.s"));
        fs::write(&asm_path, &unit.source_code)?;

        let obj_path = if options.kind == ArtifactKind::ObjectFile {
            options.output_path.clone()
        } else {
            let mut p = PathBuf::from(&options.output_path);
            p.set_file_name(format!("{base_name}.fmx.o"));
            p
        };

        // Step 1: Assemble with GNU assembler (`as --64 -g`) to emit real DWARF .debug_line.
        let assembler = Self::resolve_assembler();
        let as_output = Command::new(&assembler)
            .args(["--64", "-g"])
            .arg(&asm_path)
            .arg("-o")
            .arg(&obj_path)
            .output()?;

        if !as_output.status.success() {
            return Err(X86Error::AssembleFailed {
                assembler,
                status: as_output.status.code(),
                stderr: String::from_utf8_lossy(&as_output.stderr).into_owned(),
            });
        }

        if options.kind == ArtifactKind::ObjectFile {
            return Ok(CompiledArtifact {
                path: options.output_path.clone(),
                kind: options.kind,
                compiler_used: "fermix-x86_64-asm+as".to_string(),
                standard_flag: "--64 -g".to_string(),
                exported_symbols: unit.exported_symbols.clone(),
            });
        }

        // Step 2: Link object file into native ELF executable or shared library.
        let linker = Self::resolve_linker(options.compiler_override.as_deref());
        let mut cmd = Command::new(&linker);
        match options.kind {
            ArtifactKind::Executable => {
                cmd.arg("-no-pie");
            }
            ArtifactKind::SharedLibrary => {
                cmd.arg("-shared");
            }
            ArtifactKind::ObjectFile => unreachable!(),
        }

        cmd.arg(&obj_path).arg("-o").arg(&options.output_path);

        for lib_dir in options
            .library_search_paths
            .iter()
            .chain(options.link_search.iter())
        {
            cmd.arg(format!("-L{}", lib_dir.display()));
        }
        for rpath in options.rpaths.iter().chain(options.link_search.iter()) {
            cmd.arg(format!("-Wl,-rpath,{}", rpath.display()));
        }
        for lib in options
            .link_libraries
            .iter()
            .chain(options.link_libs.iter())
        {
            cmd.arg(format!("-l{lib}"));
        }

        let link_output = cmd.output()?;
        if !link_output.status.success() {
            return Err(X86Error::LinkFailed {
                linker,
                status: link_output.status.code(),
                stderr: String::from_utf8_lossy(&link_output.stderr).into_owned(),
            });
        }

        Ok(CompiledArtifact {
            path: options.output_path.clone(),
            kind: options.kind,
            compiler_used: "fermix-x86_64-asm+as".to_string(),
            standard_flag: "--64 -g".to_string(),
            exported_symbols: unit.exported_symbols.clone(),
        })
    }
}
