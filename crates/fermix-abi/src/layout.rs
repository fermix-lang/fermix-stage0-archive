//! Deterministic memory layout engine for `frozen struct`, `Slice`, and `Result`.

use std::collections::HashSet;
use std::fmt;

use crate::types::{
    AbiType, EnumDef, FieldDef, FieldVisibility, StructDef, StructResilience, TargetAbi, TypeLayout,
};

/// Errors returned by the ABI layout engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// A `resilient struct` was passed where a `frozen struct` layout was required,
    /// or a `resilient` type was embedded directly by value inside a `frozen struct`.
    ResilientTypeNotInlineable { struct_name: String, detail: String },
    /// Duplicate field name detected within a struct.
    DuplicateField { struct_name: String, field: String },
    /// Arithmetic overflow when computing offsets or sizes.
    SizeOverflow { context: String },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResilientTypeNotInlineable {
                struct_name,
                detail,
            } => write!(
                f,
                "cannot compute inline frozen layout for `{struct_name}`: {detail}"
            ),
            Self::DuplicateField { struct_name, field } => {
                write!(f, "duplicate field `{field}` in struct `{struct_name}`")
            }
            Self::SizeOverflow { context } => {
                write!(f, "layout size overflow while computing `{context}`")
            }
        }
    }
}

impl std::error::Error for LayoutError {}

/// Aligns `offset` upward to the next multiple of `align` (where `align` is a power of two >= 1).
pub const fn align_up(offset: usize, align: usize) -> usize {
    if align <= 1 {
        return offset;
    }
    let rem = offset % align;
    if rem == 0 {
        offset
    } else {
        offset + (align - rem)
    }
}

/// Checked version of `align_up` returning `None` on overflow.
pub fn checked_align_up(offset: usize, align: usize) -> Option<usize> {
    if align <= 1 {
        return Some(offset);
    }
    let rem = offset % align;
    if rem == 0 {
        Some(offset)
    } else {
        offset.checked_add(align - rem)
    }
}

/// Computed layout of a single field within a struct.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldLayout {
    pub name: String,
    pub ty: AbiType,
    pub visibility: FieldVisibility,
    /// Exact byte offset from the start of the enclosing struct.
    pub offset: usize,
    /// Size of this field in bytes.
    pub size: usize,
    /// Alignment requirement of this field in bytes.
    pub align: usize,
    /// Number of padding bytes inserted immediately before this field.
    pub padding_before: usize,
}

/// Deterministic C-compatible memory layout for a `frozen struct` (or concrete storage
/// of a `resilient struct` inside its defining library).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FrozenStructLayout {
    pub module: String,
    pub name: String,
    pub fields: Vec<FieldLayout>,
    /// Total byte size including internal and tail padding.
    pub size: usize,
    /// Overall alignment requirement of the struct (at least 1).
    pub align: usize,
    /// Array element stride (identical to `size` once tail-padded).
    pub stride: usize,
    /// Number of trailing padding bytes appended after the last field.
    pub tail_padding: usize,
}

impl FrozenStructLayout {
    /// Looks up the exact byte offset of a field by name.
    pub fn field_offset(&self, name: &str) -> Option<usize> {
        self.fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.offset)
    }

    /// Looks up full field layout metadata by name.
    pub fn field(&self, name: &str) -> Option<&FieldLayout> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Storage size suitable for ISO C23 structs (which require at least 1 byte if empty).
    pub const fn c_storage_size(&self) -> usize {
        if self.size == 0 { 1 } else { self.size }
    }
}

/// Deterministic ABI layout of Fermix's `(ptr, len)` fat slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SliceLayout {
    pub ptr_offset: usize,
    pub len_offset: usize,
    pub size: usize,
    pub align: usize,
}

/// Computes the ABI layout of `(ptr, len)` `Slice<T>` on `target`.
pub const fn compute_slice_layout(target: &TargetAbi) -> SliceLayout {
    SliceLayout {
        ptr_offset: 0,
        len_offset: target.ptr_size,
        size: target.ptr_size * 2,
        align: target.ptr_align,
    }
}

/// Deterministic ABI layout of Fermix's register-friendly tagged `Result<T, E>`.
///
/// Layout matches:
/// ```c
/// struct {
///     uint8_t tag; // 0 = Ok, 1 = Err
///     union { T ok; E err; } payload;
/// };
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResultLayout {
    pub tag_offset: usize,
    pub payload_offset: usize,
    pub ok_size: usize,
    pub err_size: usize,
    pub payload_size: usize,
    pub size: usize,
    pub align: usize,
    /// True when the entire `Result` fits in two general-purpose return registers
    /// (e.g. `<= 16` bytes on x86_64 SysV / AArch64 AAPCS64).
    pub is_register_friendly: bool,
}

/// Computes the deterministic `(size, align)` of any concrete inline `AbiType`.
pub fn compute_type_layout(ty: &AbiType, target: &TargetAbi) -> Result<TypeLayout, LayoutError> {
    match ty {
        AbiType::Primitive(p) => Ok(p.layout(target)),
        AbiType::Ptr => Ok(TypeLayout::new(target.ptr_size, target.ptr_align)),
        AbiType::Slice(_) => {
            let s = compute_slice_layout(target);
            Ok(TypeLayout::new(s.size, s.align))
        }
        AbiType::Result { ok, err } => {
            let r = compute_result_layout(ok, err, target)?;
            Ok(TypeLayout::new(r.size, r.align))
        }
        AbiType::Array { elem, len } => {
            let elem_layout = compute_type_layout(elem, target)?;
            let elem_stride = elem_layout.stride();
            let total = elem_stride
                .checked_mul(*len)
                .ok_or_else(|| LayoutError::SizeOverflow {
                    context: format!("array[{}; {len}]", elem.fingerprint()),
                })?;
            Ok(TypeLayout::new(total, elem_layout.align))
        }
        AbiType::FrozenStruct(layout) => Ok(TypeLayout::new(layout.size, layout.align)),
        AbiType::Enum(layout) => Ok(TypeLayout::new(layout.size, layout.align)),
        AbiType::ResilientRef { module, name } => Err(LayoutError::ResilientTypeNotInlineable {
            struct_name: format!("{module}::{name}"),
            detail: "resilient structs have opaque layout and cannot be embedded inline by value"
                .to_string(),
        }),
    }
}

/// Computes the ABI layout of `Result<ok, err>`.
pub fn compute_result_layout(
    ok: &AbiType,
    err: &AbiType,
    target: &TargetAbi,
) -> Result<ResultLayout, LayoutError> {
    let ok_layout = compute_type_layout(ok, target)?;
    let err_layout = compute_type_layout(err, target)?;

    let payload_align = ok_layout.align.max(err_layout.align).max(1);
    let payload_size = ok_layout.size.max(err_layout.size);

    let align = payload_align.max(1);
    let payload_offset =
        checked_align_up(1, payload_align).ok_or_else(|| LayoutError::SizeOverflow {
            context: "Result payload_offset".to_string(),
        })?;
    let raw_end =
        payload_offset
            .checked_add(payload_size)
            .ok_or_else(|| LayoutError::SizeOverflow {
                context: "Result raw_end".to_string(),
            })?;
    let size = checked_align_up(raw_end, align).ok_or_else(|| LayoutError::SizeOverflow {
        context: "Result total size".to_string(),
    })?;

    Ok(ResultLayout {
        tag_offset: 0,
        payload_offset,
        ok_size: ok_layout.size,
        err_size: err_layout.size,
        payload_size,
        size,
        align,
        is_register_friendly: size <= target.two_register_return_limit,
    })
}

/// Computes the deterministic C-ABI-compatible layout for a `frozen struct`.
///
/// Rejects `StructResilience::Resilient` definitions (use `compute_concrete_storage_layout`
/// inside the defining library via `resilient::build_value_witness_table`).
pub fn compute_frozen_layout(
    def: &StructDef,
    target: &TargetAbi,
) -> Result<FrozenStructLayout, LayoutError> {
    if def.resilience != StructResilience::Frozen {
        return Err(LayoutError::ResilientTypeNotInlineable {
            struct_name: def.name.clone(),
            detail: "struct is marked `resilient`; use ValueWitnessTable instead of frozen layout"
                .to_string(),
        });
    }
    compute_fields_layout(&def.module, &def.name, &def.fields, target)
}

/// Internal helper shared by `frozen struct` layout and the library-private concrete
/// storage layout of a `resilient struct`.
pub(crate) fn compute_fields_layout(
    module: &str,
    name: &str,
    fields: &[FieldDef],
    target: &TargetAbi,
) -> Result<FrozenStructLayout, LayoutError> {
    let mut seen = HashSet::with_capacity(fields.len());
    let mut computed_fields = Vec::with_capacity(fields.len());
    let mut current_offset: usize = 0;
    let mut max_align: usize = 1;

    for field in fields {
        if !seen.insert(field.name.as_str()) {
            return Err(LayoutError::DuplicateField {
                struct_name: name.to_string(),
                field: field.name.clone(),
            });
        }

        let ty_layout = compute_type_layout(&field.ty, target)?;
        let field_align = ty_layout.align.max(1);
        max_align = max_align.max(field_align);

        let aligned_offset = checked_align_up(current_offset, field_align).ok_or_else(|| {
            LayoutError::SizeOverflow {
                context: format!("{name}.{}", field.name),
            }
        })?;
        let padding_before = aligned_offset - current_offset;

        current_offset = aligned_offset.checked_add(ty_layout.size).ok_or_else(|| {
            LayoutError::SizeOverflow {
                context: format!("{name}.{} end", field.name),
            }
        })?;

        computed_fields.push(FieldLayout {
            name: field.name.clone(),
            ty: field.ty.clone(),
            visibility: field.visibility,
            offset: aligned_offset,
            size: ty_layout.size,
            align: field_align,
            padding_before,
        });
    }

    let size =
        checked_align_up(current_offset, max_align).ok_or_else(|| LayoutError::SizeOverflow {
            context: format!("{name} tail padding"),
        })?;
    let tail_padding = size - current_offset;

    Ok(FrozenStructLayout {
        module: module.to_string(),
        name: name.to_string(),
        fields: computed_fields,
        size,
        align: max_align,
        stride: size,
        tail_padding,
    })
}

/// Computed ABI layout for a single variant of a Fermix `enum`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnumVariantLayout {
    pub name: String,
    pub tag: u32,
    pub is_tuple: bool,
    pub fields: Vec<FieldLayout>,
    pub payload_size: usize,
    pub payload_align: usize,
}

/// Deterministic C23-compatible ABI layout for a Fermix `enum`:
/// ```c
/// typedef struct <Name> {
///     uint32_t tag;
///     union {
///         uint8_t _fermix_unit;
///         struct { ... } v_<Variant>;
///     } payload;
/// } <Name>;
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnumLayout {
    pub module: String,
    pub name: String,
    pub variants: Vec<EnumVariantLayout>,
    pub tag_offset: usize,
    pub payload_offset: usize,
    pub payload_size: usize,
    pub payload_align: usize,
    pub size: usize,
    pub align: usize,
    pub is_unit_only: bool,
}

/// Computes the deterministic C23-ABI-compatible layout for a Fermix `enum`.
pub fn compute_enum_layout(def: &EnumDef, target: &TargetAbi) -> Result<EnumLayout, LayoutError> {
    let mut variant_layouts = Vec::with_capacity(def.variants.len());
    let mut max_payload_size: usize = 1; // `uint8_t _fermix_unit`
    let mut max_payload_align: usize = 1;
    let mut is_unit_only = true;

    for v in &def.variants {
        if v.fields.is_empty() {
            variant_layouts.push(EnumVariantLayout {
                name: v.name.clone(),
                tag: v.tag,
                is_tuple: v.is_tuple,
                fields: Vec::new(),
                payload_size: 0,
                payload_align: 1,
            });
        } else {
            is_unit_only = false;
            let struct_layout = compute_fields_layout(
                &def.module,
                &format!("{}::{}", def.name, v.name),
                &v.fields,
                target,
            )?;
            let vsize = struct_layout.c_storage_size();
            let valign = struct_layout.align.max(1);
            max_payload_size = max_payload_size.max(vsize);
            max_payload_align = max_payload_align.max(valign);
            variant_layouts.push(EnumVariantLayout {
                name: v.name.clone(),
                tag: v.tag,
                is_tuple: v.is_tuple,
                fields: struct_layout.fields,
                payload_size: vsize,
                payload_align: valign,
            });
        }
    }

    let payload_size = checked_align_up(max_payload_size, max_payload_align).ok_or_else(|| {
        LayoutError::SizeOverflow {
            context: format!("enum {} payload", def.name),
        }
    })?;
    let align = 4usize.max(max_payload_align);
    let payload_offset =
        checked_align_up(4, max_payload_align).ok_or_else(|| LayoutError::SizeOverflow {
            context: format!("enum {} payload_offset", def.name),
        })?;
    let raw_end =
        payload_offset
            .checked_add(payload_size)
            .ok_or_else(|| LayoutError::SizeOverflow {
                context: format!("enum {} raw_end", def.name),
            })?;
    let size = checked_align_up(raw_end, align).ok_or_else(|| LayoutError::SizeOverflow {
        context: format!("enum {} total size", def.name),
    })?;

    Ok(EnumLayout {
        module: def.module.clone(),
        name: def.name.clone(),
        variants: variant_layouts,
        tag_offset: 0,
        payload_offset,
        payload_size,
        payload_align: max_payload_align,
        size,
        align,
        is_unit_only,
    })
}

#[cfg(test)]
mod ilp32_lp64_tests {
    use super::*;
    use crate::types::{FieldDef, PrimitiveType, StructDef, StructResilience, TargetAbi};

    #[test]
    fn abi_v1_rc_fixed_and_pointer_width_layouts_ilp32_vs_lp64() {
        let ilp32 = TargetAbi::ilp32();
        let lp64 = TargetAbi::x86_64_sysv();

        // Pure fixed-width struct + [u32; 4]: layout-invariant across ILP32 and LP64.
        let fixed_def = StructDef {
            module: "abi_rc".to_string(),
            name: "FixedLayoutFrame".to_string(),
            resilience: StructResilience::Frozen,
            fields: vec![
                FieldDef::public("ts_ns", AbiType::Primitive(PrimitiveType::U64)),
                FieldDef::public("seq", AbiType::Primitive(PrimitiveType::U32)),
                FieldDef::public("flags", AbiType::Primitive(PrimitiveType::U16)),
                FieldDef::public("tag", AbiType::Primitive(PrimitiveType::U8)),
                FieldDef::public("active", AbiType::Primitive(PrimitiveType::Bool)),
                FieldDef::public(
                    "lanes",
                    AbiType::Array {
                        elem: Box::new(AbiType::Primitive(PrimitiveType::U32)),
                        len: 4,
                    },
                ),
            ],
        };
        let fixed_32 = compute_frozen_layout(&fixed_def, &ilp32).unwrap();
        let fixed_64 = compute_frozen_layout(&fixed_def, &lp64).unwrap();
        assert_eq!(fixed_32.size, 32);
        assert_eq!(fixed_64.size, 32);
        assert_eq!(fixed_32.align, 8);
        assert_eq!(fixed_64.align, 8);
        for (f32, f64) in fixed_32.fields.iter().zip(fixed_64.fields.iter()) {
            assert_eq!(f32.offset, f64.offset, "offset mismatch for {}", f32.name);
        }
        assert_eq!(fixed_32.field_offset("lanes"), Some(16));

        // Pointer-width struct (`usize`, `isize`, `u32`): 12B on ILP32 vs 24B on LP64.
        let ptr_def = StructDef {
            module: "abi_rc".to_string(),
            name: "PtrWidthSpan".to_string(),
            resilience: StructResilience::Frozen,
            fields: vec![
                FieldDef::public("offset", AbiType::Primitive(PrimitiveType::Usize)),
                FieldDef::public("delta", AbiType::Primitive(PrimitiveType::Isize)),
                FieldDef::public("count", AbiType::Primitive(PrimitiveType::U32)),
            ],
        };
        let ptr_32 = compute_frozen_layout(&ptr_def, &ilp32).unwrap();
        let ptr_64 = compute_frozen_layout(&ptr_def, &lp64).unwrap();
        assert_eq!(ptr_32.size, 12);
        assert_eq!(ptr_32.align, 4);
        assert_eq!(ptr_32.field_offset("delta"), Some(4));
        assert_eq!(ptr_32.field_offset("count"), Some(8));

        assert_eq!(ptr_64.size, 24);
        assert_eq!(ptr_64.align, 8);
        assert_eq!(ptr_64.field_offset("delta"), Some(8));
        assert_eq!(ptr_64.field_offset("count"), Some(16));

        // Slice `(ptr, len)` layout: 8B on ILP32, 16B on LP64.
        let slice_32 = compute_slice_layout(&ilp32);
        let slice_64 = compute_slice_layout(&lp64);
        assert_eq!(
            (slice_32.size, slice_32.align, slice_32.len_offset),
            (8, 4, 4)
        );
        assert_eq!(
            (slice_64.size, slice_64.align, slice_64.len_offset),
            (16, 8, 8)
        );
    }
}
