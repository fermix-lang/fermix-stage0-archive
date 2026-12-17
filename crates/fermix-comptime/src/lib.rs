//! `fermix-comptime` — Deterministic, fuel-limited compile-time evaluation, type reflection,
//! automatic `SoA` layout expansion, generic monomorphization, and generational `Arena[T]`
//! generation for Fermix v0.1.
//!
//! Zero external crate dependencies (depends solely on `fermix-syntax`).

#![forbid(unsafe_code)]

pub mod arena;
pub mod error;
pub mod eval;
pub mod monomorphize;
pub mod render;
pub mod soa;
pub mod value;

pub use arena::{ArenaExpansion, expand_arena_struct};
pub use error::ComptimeError;
pub use eval::{ComptimeConfig, ComptimeEngine, DEFAULT_FUEL_LIMIT, DEFAULT_MAX_RECURSION_DEPTH};
pub use monomorphize::{
    DEFAULT_MONO_FUEL_LIMIT, mangle_generic_name, monomorphize_module,
    monomorphize_module_with_fuel,
};
pub use render::{
    render_expr, render_impl_decl, render_item, render_struct_decl, render_type_expr,
};
pub use soa::{expand_soa_struct, expand_soa_struct_named, reflect_module_structs, reflect_struct};
pub use value::{ComptimeValue, ReflectedField, StructReflection, parse_int_literal};
