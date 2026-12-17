//! Backend-agnostic code generation trait and compilation configuration types.

use std::fmt;
use std::path::PathBuf;

use fermix_abi::TargetAbi;

use crate::mir::MirModule;

/// Kind of native build artifact to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    /// Standalone native executable binary.
    Executable,
    /// Position-independent dynamic shared library (`.so`).
    SharedLibrary,
    /// Relocatable object file (`.o`).
    ObjectFile,
}

/// Runtime profile controlling hosted (`libc`), bare-metal freestanding, or audit code generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodegenProfile {
    #[default]
    Hosted,
    Freestanding,
    Audit,
}

/// Target ISO C language standard for emitted C source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CStandard {
    #[default]
    C23,
    C99,
    C89,
}

impl CStandard {
    pub fn gcc_flag(self) -> &'static str {
        match self {
            Self::C23 => "-std=c23",
            Self::C99 => "-std=c99",
            Self::C89 => "-std=c89",
        }
    }
}

/// Options controlling MIR-to-target lowering.
#[derive(Debug, Clone)]
pub struct CodegenOptions {
    pub target: TargetAbi,
    /// Emit compile-time `static_assert` layout verification checks against `fermix-abi`.
    pub emit_abi_assertions: bool,
    /// Emit a C23 `main()` test runner executing all `is_test` functions.
    pub test_harness: bool,
    /// Runtime profile (`Hosted` vs `Freestanding`).
    pub profile: CodegenProfile,
    /// Target ISO C standard (`C23`, `C99`, `C89`).
    pub c_std: CStandard,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            target: TargetAbi::host(),
            emit_abi_assertions: true,
            test_harness: false,
            profile: CodegenProfile::Hosted,
            c_std: CStandard::C23,
        }
    }
}

/// Options controlling native compilation and linking of an [`EmittedUnit`].
#[derive(Debug, Clone)]
pub struct CompileOptions {
    pub output_path: PathBuf,
    pub kind: ArtifactKind,
    /// Directory paths searched for shared libraries (`-L<dir>`).
    pub library_search_paths: Vec<PathBuf>,
    /// Runtime library search paths embedded via `-Wl,-rpath,<dir>`.
    pub rpaths: Vec<PathBuf>,
    /// Library names to link (`-l<name>`).
    pub link_libraries: Vec<String>,
    /// Additional library names to link (`-l<name>`).
    pub link_libs: Vec<String>,
    /// Additional library search directories (`-L<dir>` and `-Wl,-rpath,<dir>`).
    pub link_search: Vec<PathBuf>,
    /// Optional explicit C compiler path/name override (defaults to `CC`, `cc`, or `gcc`).
    pub compiler_override: Option<String>,
    /// Optimization level (`0`, `1`, `2`, `3`).
    pub opt_level: u8,
    /// Enable host-specific CPU instruction tuning (`-march=native`).
    pub native_cpu: bool,
    /// Enable Link-Time Optimization (`-flto`).
    pub lto: bool,
}

impl CompileOptions {
    pub fn executable(output_path: impl Into<PathBuf>) -> Self {
        Self {
            output_path: output_path.into(),
            kind: ArtifactKind::Executable,
            library_search_paths: Vec::new(),
            rpaths: Vec::new(),
            link_libraries: Vec::new(),
            link_libs: Vec::new(),
            link_search: Vec::new(),
            compiler_override: None,
            opt_level: 2,
            native_cpu: false,
            lto: false,
        }
    }

    pub fn shared_library(output_path: impl Into<PathBuf>) -> Self {
        Self {
            output_path: output_path.into(),
            kind: ArtifactKind::SharedLibrary,
            library_search_paths: Vec::new(),
            rpaths: Vec::new(),
            link_libraries: Vec::new(),
            link_libs: Vec::new(),
            link_search: Vec::new(),
            compiler_override: None,
            opt_level: 2,
            native_cpu: false,
            lto: false,
        }
    }
}

/// Lowered textual/IR unit produced by a [`Backend`] prior to native compilation.
#[derive(Debug, Clone)]
pub struct EmittedUnit {
    pub module_name: String,
    pub source_code: String,
    pub exported_symbols: Vec<String>,
}

/// Metadata describing a successfully compiled native artifact on disk.
#[derive(Debug, Clone)]
pub struct CompiledArtifact {
    pub path: PathBuf,
    pub kind: ArtifactKind,
    pub compiler_used: String,
    pub standard_flag: String,
    pub exported_symbols: Vec<String>,
}

/// Pluggable code generation backend trait for Fermix.
pub trait Backend {
    type Error: fmt::Display + fmt::Debug;

    /// Short human-readable backend identifier (e.g. `"c23"`).
    fn name(&self) -> &'static str;

    /// Lowers a Fermix [`MirModule`] into target source/IR code.
    fn emit_module(
        &self,
        module: &MirModule,
        options: &CodegenOptions,
    ) -> Result<EmittedUnit, Self::Error>;

    /// Compiles an [`EmittedUnit`] into a real native binary, `.so`, or `.o` artifact.
    fn compile_artifact(
        &self,
        unit: &EmittedUnit,
        options: &CompileOptions,
    ) -> Result<CompiledArtifact, Self::Error>;

    /// Convenience helper that lowers and compiles a module in one step.
    fn compile_module(
        &self,
        module: &MirModule,
        codegen_opts: &CodegenOptions,
        compile_opts: &CompileOptions,
    ) -> Result<CompiledArtifact, Self::Error> {
        let unit = self.emit_module(module, codegen_opts)?;
        self.compile_artifact(&unit, compile_opts)
    }
}
