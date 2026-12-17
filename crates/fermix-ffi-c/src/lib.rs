//! Zero-dependency C23/C++23 bidirectional FFI crate for Fermix (`fermix-ffi-c`).
//!
//! This crate forbids `unsafe` code and depends solely on `fermix-abi`:
//! - [`c_import`]: Zero-dependency lexer & parser for C11/C23 headers that produces
//!   structured [`CModule`] IR, non-panicking warning diagnostics for unsupported C
//!   constructs, and clean Fermix `frozen struct` + `extern "C" fn` declarations.
//! - [`c_export`]: Deterministic C23/C++23 `.h` header generator consuming
//!   canonical [`fermix_abi::AbiModule`] (or `StructDef` + `ExportedFn` specs),
//!   emitting `_Static_assert` layout verification and opaque `fermix_vwt_t`
//!   resilient accessors.

#![forbid(unsafe_code)]

pub mod c_export;
pub mod c_import;
pub mod types;

pub use c_export::{
    ExportError, ExportedHeader, export_abi_module_c_header, export_c_header,
    export_c_header_with_enums,
};
pub use c_import::{emit_fermix_bindings, import_c_header, parse_c_header};
pub use types::{
    CConstDecl, CConstValue, CEnumDecl, CEnumVariant, CFieldDecl, CFunctionDecl, CHeaderConfig,
    CHeaderStandard, CModule, CParamDecl, CStructDecl, CType, CTypedefDecl, DiagnosticSeverity,
    ExportedFn, ExportedParam, FfiDiagnostic, ParamPassMode,
};
