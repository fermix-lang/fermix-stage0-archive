//! Zero-dependency bidirectional Rust <-> Fermix FFI crate.
//!
//! Provides:
//! - [`rust_bindgen`]: Fermix -> Rust safe binding generator consuming canonical
//!   [`fermix_abi::AbiModule`] (or `FermixModuleSpec`) for `frozen struct`,
//!   `resilient struct` (RAII + `"FMX1"` ValueWitnessTable), unit/payload enums,
//!   slices, and MVS-mode (`let` / `inout` / `sink`) exported functions.
//! - [`export_macro`]: Declarative [`fermix_export!`] macro (zero proc-macro / external
//!   dependencies) and `.fmx` / C23 `.h` manifest emitters for Rust -> Fermix/C interop.

pub mod export_macro;
pub mod rust_bindgen;

pub use export_macro::{
    ExportManifest, ExportedFn, ExportedParam, emit_c23_header, emit_fermix_extern_declarations,
    export_function_symbol, export_struct_align_symbol, export_struct_field_offset_symbol,
    export_struct_size_symbol,
};
pub use rust_bindgen::{
    BindgenError, FermixFunction, FermixModuleSpec, FermixParam, GeneratedRustBindings, MvsMode,
    RustBindgenConfig, generate_rust_bindings, generate_rust_bindings_from_abi_module,
};
