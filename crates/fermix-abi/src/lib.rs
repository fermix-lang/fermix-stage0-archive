//! Fermix Stable ABI Layout Engine, ValueWitnessTable Descriptors, and Symbol Mangler.
//!
//! This crate has zero external dependencies and provides deterministic ABI
//! calculations for:
//! - `frozen struct` layouts (exact field offsets, alignment, internal and tail padding)
//! - register-friendly `Result<T, E>` and `(ptr, len)` `Slice<T>` ABI layouts
//! - `resilient struct` `ValueWitnessTable` metadata descriptors and runtime
//!   `FermixValueWitnessTable` move/copy/destroy witnesses for binary-compatible
//!   dynamic library evolution
//! - deterministic symbol mangling (`fermix_v1__<module>__<name>__<hash>`) supporting
//!   multi-version coexistence in the same process
//! - canonical `AbiModule` and closed `AbiTypeKind` SSOT for C/Rust/verify projections

pub mod layout;
pub mod mangle;
pub mod module;
pub mod resilient;
pub mod types;

pub use layout::{
    EnumLayout, EnumVariantLayout, FieldLayout, FrozenStructLayout, LayoutError, ResultLayout,
    SliceLayout, align_up, compute_enum_layout, compute_frozen_layout, compute_result_layout,
    compute_slice_layout, compute_type_layout,
};
pub use mangle::{
    AbiVersion, ParsedSymbol, SymbolKey, SymbolKind, mangle_symbol, parse_mangled_symbol,
    sha256_hex, sha256_hex_16,
};
pub use module::{AbiFunction, AbiModule, AbiParam, AbiParamMode, AbiTypeKind};
pub use resilient::{
    AssignWithCopyFn, AssignWithTakeFn, DestroyFn, FERMIX_VWT_MAGIC,
    FERMIX_VWT_MOVE_WITNESS_ABI_VERSION, FermixValueWitnessTable, InitDefaultFn, InitWithCopyFn,
    InitWithTakeFn, ResilientFieldDescriptor, ValueWitnessFlags, ValueWitnessTable,
    build_value_witness_table, build_value_witness_table_with_destructor, default_assign_with_copy,
    default_destroy, default_init_default, default_init_with_copy, trivial_assign_with_take,
    trivial_init_with_take,
};
pub use types::{
    AbiType, EnumDef, EnumVariantDef, FieldDef, FieldVisibility, PrimitiveType, StructDef,
    StructResilience, TargetAbi, TypeLayout,
};
