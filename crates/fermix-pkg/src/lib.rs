//! `fermix-pkg` — Zero-dependency project manifest parser, multi-file module resolver,
//! deterministic source formatter, and LSP server core for Fermix v0.1.

#![forbid(unsafe_code)]

pub mod cache;
pub mod fmt;
pub mod lsp;
pub mod manifest;
pub mod resolver;

pub use cache::{BuildCache, CacheGcReport, CacheKeyInput, CacheStats, platform_artifact_ext};
pub use fmt::format_fermix_source;
pub use lsp::{JsonValue, LspServer, read_lsp_message, write_lsp_message};
pub use manifest::{
    BuildConfig, FfiConfig, Manifest, ManifestError, PackageConfig, parse_manifest,
};
pub use resolver::{ResolveError, ResolvedModule, ResolvedProgram, resolve_entry, resolve_project};
