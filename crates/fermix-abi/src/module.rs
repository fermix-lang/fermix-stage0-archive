//! Canonical ABI module IR (`AbiModule`) serving as the Single Source of Truth
//! (SSOT) for C header export (`export-h`), zero-`unsafe` Rust bindings
//! (`bindgen-rust`), and future verification projections (`--profile=verify`).

use crate::mangle::AbiVersion;
use crate::types::{AbiType, EnumDef, StructDef};

/// Closed classification of canonical ABI type kinds shared across Stage-0 and
/// Stage-1 projections.
///
/// Exhaustive `match` over `AbiTypeKind` (with no wildcard arm) guarantees at
/// compile time that adding any new ABI type updates every projection backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbiTypeKind {
    Prim,
    FixedArray,
    Slice,
    Inout,
    Enum,
    Struct,
    Ptr,
}

impl AbiType {
    /// Classifies this ABI type into the closed [`AbiTypeKind`] SSOT enum.
    pub const fn kind(&self) -> AbiTypeKind {
        match self {
            Self::Primitive(_) => AbiTypeKind::Prim,
            Self::Array { .. } => AbiTypeKind::FixedArray,
            Self::Slice(_) => AbiTypeKind::Slice,
            Self::Enum(_) => AbiTypeKind::Enum,
            Self::FrozenStruct(_) | Self::ResilientRef { .. } | Self::Result { .. } => {
                AbiTypeKind::Struct
            }
            Self::Ptr => AbiTypeKind::Ptr,
        }
    }
}

/// Parameter passing mode across the Fermix ABI boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbiParamMode {
    /// Immutable borrow (`let x: T`).
    Let,
    /// Exclusive mutable in-place borrow (`inout x: T`).
    Inout,
    /// Ownership transfer by value (`sink x: T`).
    Sink,
}

/// A single parameter in a canonical [`AbiFunction`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AbiParam {
    pub name: String,
    pub mode: AbiParamMode,
    pub ty: AbiType,
}

impl AbiParam {
    pub fn new(name: impl Into<String>, mode: AbiParamMode, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode,
            ty,
        }
    }

    /// Classifies this parameter into the closed [`AbiTypeKind`] SSOT enum,
    /// distinguishing `inout T` (non-slice) as [`AbiTypeKind::Inout`] while
    /// keeping `inout [T]` as [`AbiTypeKind::Slice`].
    pub const fn kind(&self) -> AbiTypeKind {
        match (&self.ty, self.mode) {
            (AbiType::Slice(_), _) => AbiTypeKind::Slice,
            (_, AbiParamMode::Inout) => AbiTypeKind::Inout,
            (ty, _) => ty.kind(),
        }
    }
}

/// A single exported or public function in a canonical [`AbiModule`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AbiFunction {
    pub module: String,
    pub name: String,
    /// True when declared with `export "C"`.
    pub is_export_c: bool,
    /// True when declared with `export` (ABI-mangled).
    pub is_export_abi: bool,
    /// True when declared with `pub`.
    pub is_pub: bool,
    pub params: Vec<AbiParam>,
    pub ret: AbiType,
    pub doc: Option<String>,
}

/// Canonical Single Source of Truth (SSOT) describing a Fermix module's public
/// ABI surface: structs (`frozen` and `resilient`), enums, and exported/public
/// function signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiModule {
    pub module_name: String,
    pub abi_version: AbiVersion,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub functions: Vec<AbiFunction>,
}
