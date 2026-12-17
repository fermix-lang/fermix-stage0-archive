//! Core ABI type system and target architecture descriptions for Fermix.

use crate::layout::{EnumLayout, FrozenStructLayout};

/// Target platform ABI parameters controlling pointer width and scalar alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetAbi {
    /// Human-readable target identifier (e.g. `"x86_64-unknown-linux-gnu"`).
    pub triple: &'static str,
    /// Pointer size in bytes (typically 8 on 64-bit targets, 4 on 32-bit targets).
    pub ptr_size: usize,
    /// Pointer alignment in bytes.
    pub ptr_align: usize,
    /// Maximum alignment of fundamental scalar types (e.g. 8 or 16).
    pub max_scalar_align: usize,
    /// Maximum byte size eligible for two-register return values (e.g. `RAX:RDX` = 16 bytes).
    pub two_register_return_limit: usize,
}

impl TargetAbi {
    /// Standard x86_64 System V AMD64 ABI (Linux, BSD, macOS x86_64).
    pub const fn x86_64_sysv() -> Self {
        Self {
            triple: "x86_64-unknown-linux-gnu",
            ptr_size: 8,
            ptr_align: 8,
            max_scalar_align: 8,
            two_register_return_limit: 16,
        }
    }

    /// Standard AArch64 AAPCS64 ABI (Linux, macOS arm64).
    pub const fn aarch64_aapcs64() -> Self {
        Self {
            triple: "aarch64-unknown-linux-gnu",
            ptr_size: 8,
            ptr_align: 8,
            max_scalar_align: 8,
            two_register_return_limit: 16,
        }
    }

    /// 32-bit x86 / wasm32-style ABI.
    pub const fn ilp32() -> Self {
        Self {
            triple: "wasm32-unknown-unknown",
            ptr_size: 4,
            ptr_align: 4,
            max_scalar_align: 8,
            two_register_return_limit: 8,
        }
    }

    /// Returns the ABI matching the current compilation host.
    pub const fn host() -> Self {
        #[cfg(target_arch = "aarch64")]
        {
            Self::aarch64_aapcs64()
        }
        #[cfg(target_pointer_width = "32")]
        {
            Self::ilp32()
        }
        #[cfg(not(any(target_arch = "aarch64", target_pointer_width = "32")))]
        {
            Self::x86_64_sysv()
        }
    }
}

/// Basic size/alignment pair for any concrete ABI type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeLayout {
    pub size: usize,
    pub align: usize,
}

impl TypeLayout {
    pub const fn new(size: usize, align: usize) -> Self {
        Self { size, align }
    }

    /// Byte stride between consecutive elements in an array.
    pub const fn stride(self) -> usize {
        crate::layout::align_up(self.size, self.align)
    }
}

/// Built-in scalar primitive types in Fermix's stable ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimitiveType {
    Unit,
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
}

impl PrimitiveType {
    /// Returns the deterministic `(size, align)` for this primitive on `target`.
    pub const fn layout(self, target: &TargetAbi) -> TypeLayout {
        match self {
            Self::Unit => TypeLayout::new(0, 1),
            Self::Bool | Self::I8 | Self::U8 => TypeLayout::new(1, 1),
            Self::I16 | Self::U16 => TypeLayout::new(2, 2),
            Self::I32 | Self::U32 | Self::F32 => TypeLayout::new(4, 4),
            Self::I64 | Self::U64 | Self::F64 => TypeLayout::new(8, 8),
            Self::Isize | Self::Usize => TypeLayout::new(target.ptr_size, target.ptr_align),
        }
    }

    /// Stable canonical ABI type tag used in symbol fingerprinting and diagnostics.
    pub const fn abi_tag(self) -> &'static str {
        match self {
            Self::Unit => "unit",
            Self::Bool => "bool",
            Self::I8 => "i8",
            Self::U8 => "u8",
            Self::I16 => "i16",
            Self::U16 => "u16",
            Self::I32 => "i32",
            Self::U32 => "u32",
            Self::I64 => "i64",
            Self::U64 => "u64",
            Self::Isize => "isize",
            Self::Usize => "usize",
            Self::F32 => "f32",
            Self::F64 => "f64",
        }
    }
}

/// Complete ABI type representation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AbiType {
    Primitive(PrimitiveType),
    /// Raw or managed pointer (always pointer-sized).
    Ptr,
    /// Fat slice `(ptr, len)` referencing contiguous elements of `elem`.
    Slice(Box<AbiType>),
    /// Register-friendly tagged `Result<ok, err>`.
    Result {
        ok: Box<AbiType>,
        err: Box<AbiType>,
    },
    /// Fixed-length homogeneous array `[elem; len]`.
    Array {
        elem: Box<AbiType>,
        len: usize,
    },
    /// Inline by-value `frozen struct` with fixed layout.
    FrozenStruct(FrozenStructLayout),
    /// Inline by-value tagged `enum` with C23-compatible `tag` + `union payload` layout.
    Enum(EnumLayout),
    /// Opaque `resilient struct` passed indirectly across ABI boundaries.
    /// Its concrete size/alignment are only known at runtime via its `ValueWitnessTable`.
    ResilientRef {
        module: String,
        name: String,
    },
}

impl AbiType {
    /// Produces a deterministic canonical type descriptor string for fingerprinting.
    pub fn fingerprint(&self) -> String {
        match self {
            Self::Primitive(p) => p.abi_tag().to_string(),
            Self::Ptr => "ptr".to_string(),
            Self::Slice(elem) => format!("slice<{}>", elem.fingerprint()),
            Self::Result { ok, err } => {
                format!("result<{},{}>", ok.fingerprint(), err.fingerprint())
            }
            Self::Array { elem, len } => format!("array<{};{}>", elem.fingerprint(), len),
            Self::FrozenStruct(layout) => format!("frozen<{}:{}>", layout.module, layout.name),
            Self::Enum(layout) => format!("enum<{}:{}>", layout.module, layout.name),
            Self::ResilientRef { module, name } => format!("resilient<{module}:{name}>"),
        }
    }
}

/// Visibility of a struct field across the module/ABI boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldVisibility {
    Public,
    Private,
}

/// ABI stability contract of a struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StructResilience {
    /// Fixed layout baked into callers; reordering or adding fields is a breaking ABI change.
    Frozen,
    /// Opaque layout across dynamic library boundaries; accessed via `ValueWitnessTable`.
    Resilient,
}

/// Field declaration in a struct definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldDef {
    pub name: String,
    pub ty: AbiType,
    pub visibility: FieldVisibility,
}

impl FieldDef {
    pub fn public(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            visibility: FieldVisibility::Public,
        }
    }

    pub fn private(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            visibility: FieldVisibility::Private,
        }
    }
}

/// Complete struct definition passed into the layout engine or VWT builder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StructDef {
    pub module: String,
    pub name: String,
    pub resilience: StructResilience,
    pub fields: Vec<FieldDef>,
}

/// A single variant in a Fermix `enum` definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnumVariantDef {
    pub name: String,
    pub tag: u32,
    /// True for tuple-style variants (`Variant(T0, T1)`), false for unit or struct-style variants.
    pub is_tuple: bool,
    /// Payload fields (empty for unit variants; `f0, f1, ...` for tuple variants).
    pub fields: Vec<FieldDef>,
}

impl EnumVariantDef {
    pub fn unit(name: impl Into<String>, tag: u32) -> Self {
        Self {
            name: name.into(),
            tag,
            is_tuple: false,
            fields: Vec::new(),
        }
    }

    pub fn tuple(name: impl Into<String>, tag: u32, tys: Vec<AbiType>) -> Self {
        let fields = tys
            .into_iter()
            .enumerate()
            .map(|(i, ty)| FieldDef::public(format!("f{i}"), ty))
            .collect();
        Self {
            name: name.into(),
            tag,
            is_tuple: true,
            fields,
        }
    }

    pub fn struct_variant(name: impl Into<String>, tag: u32, fields: Vec<FieldDef>) -> Self {
        Self {
            name: name.into(),
            tag,
            is_tuple: false,
            fields,
        }
    }
}

/// Complete `enum` definition passed into the ABI layout engine and FFI generators.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnumDef {
    pub module: String,
    pub name: String,
    pub variants: Vec<EnumVariantDef>,
}
