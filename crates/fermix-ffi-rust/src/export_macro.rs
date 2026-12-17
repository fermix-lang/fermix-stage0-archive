//! Zero-dependency Rust -> Fermix export macro (`fermix_export!`) and manifest emitters.
//!
//! `fermix_export!` is a pure declarative `macro_rules!` macro (no proc-macros, no
//! external crates) that exports `#[repr(C)]` Rust structs (with deterministic
//! companion layout metadata symbols) and `extern "C"` functions under canonical
//! `fermix_v1__<module>__<name>` symbol names.
//!
//! Companion emitters [`emit_fermix_extern_declarations`] and [`emit_c23_header`]
//! generate matching `.fmx` `extern "C"` declarations and ISO C23 `.h` headers
//! (complete with `_Static_assert` layout verification).

use std::fmt::Write as _;

use fermix_abi::{
    AbiType, AbiVersion, FieldVisibility, LayoutError, PrimitiveType, StructDef, StructResilience,
    TargetAbi, compute_frozen_layout,
};

use crate::rust_bindgen::MvsMode;

/// Declarative zero-dependency export macro for Rust -> Fermix / C23 FFI.
///
/// # Example
/// ```ignore
/// fermix_ffi_rust::fermix_export! {
///     module "physics";
///
///     pub struct Body {
///         pub mass: f64,
///         pub vx: f64,
///         pub vy: f64,
///     }
///
///     pub fn kinetic_energy(body: *const Body) -> f64 {
///         let b = unsafe { &*body };
///         0.5 * b.mass * (b.vx * b.vx + b.vy * b.vy)
///     }
/// }
/// ```
#[macro_export]
macro_rules! fermix_export {
    (module $mod_name:literal; $($rest:tt)*) => {
        $crate::__fermix_export_items!($mod_name; $($rest)*);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __fermix_export_items {
    ($mod_name:literal;) => {};

    // Export a #[repr(C)] struct + companion layout metadata extern "C" functions.
    (
        $mod_name:literal;
        $(#[$meta:meta])*
        pub struct $name:ident {
            $(
                $(#[$fmeta:meta])*
                pub $field:ident : $fty:ty
            ),* $(,)?
        }
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        #[repr(C)]
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct $name {
            $(
                $(#[$fmeta])*
                pub $field: $fty,
            )*
        }

        const _: () = {
            #[unsafe(export_name = concat!("fermix_v1__", $mod_name, "__", stringify!($name), "__size"))]
            pub extern "C" fn __fermix_layout_size() -> usize {
                core::mem::size_of::<$name>()
            }

            #[unsafe(export_name = concat!("fermix_v1__", $mod_name, "__", stringify!($name), "__align"))]
            pub extern "C" fn __fermix_layout_align() -> usize {
                core::mem::align_of::<$name>()
            }

            $(
                const _: () = {
                    #[unsafe(export_name = concat!(
                        "fermix_v1__",
                        $mod_name,
                        "__",
                        stringify!($name),
                        "__offset_",
                        stringify!($field)
                    ))]
                    pub extern "C" fn __fermix_field_offset() -> usize {
                        core::mem::offset_of!($name, $field)
                    }
                };
            )*
        };

        $crate::__fermix_export_items!($mod_name; $($rest)*);
    };

    // Export a safe-signature extern "C" function with return type.
    (
        $mod_name:literal;
        $(#[$meta:meta])*
        pub fn $fname:ident ( $($pname:ident : $pty:ty),* $(,)? ) -> $ret:ty $body:block
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        #[unsafe(export_name = concat!("fermix_v1__", $mod_name, "__", stringify!($fname)))]
        pub extern "C" fn $fname ( $($pname : $pty),* ) -> $ret $body

        $crate::__fermix_export_items!($mod_name; $($rest)*);
    };

    // Export a safe-signature extern "C" function returning unit.
    (
        $mod_name:literal;
        $(#[$meta:meta])*
        pub fn $fname:ident ( $($pname:ident : $pty:ty),* $(,)? ) $body:block
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        #[unsafe(export_name = concat!("fermix_v1__", $mod_name, "__", stringify!($fname)))]
        pub extern "C" fn $fname ( $($pname : $pty),* ) $body

        $crate::__fermix_export_items!($mod_name; $($rest)*);
    };

    // Export an unsafe extern "C" function with return type.
    (
        $mod_name:literal;
        $(#[$meta:meta])*
        pub unsafe fn $fname:ident ( $($pname:ident : $pty:ty),* $(,)? ) -> $ret:ty $body:block
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        #[unsafe(export_name = concat!("fermix_v1__", $mod_name, "__", stringify!($fname)))]
        pub unsafe extern "C" fn $fname ( $($pname : $pty),* ) -> $ret $body

        $crate::__fermix_export_items!($mod_name; $($rest)*);
    };

    // Export an unsafe extern "C" function returning unit.
    (
        $mod_name:literal;
        $(#[$meta:meta])*
        pub unsafe fn $fname:ident ( $($pname:ident : $pty:ty),* $(,)? ) $body:block
        $($rest:tt)*
    ) => {
        $(#[$meta])*
        #[unsafe(export_name = concat!("fermix_v1__", $mod_name, "__", stringify!($fname)))]
        pub unsafe extern "C" fn $fname ( $($pname : $pty),* ) $body

        $crate::__fermix_export_items!($mod_name; $($rest)*);
    };
}

/// Deterministic exported symbol name matching `fermix_export!` for a function.
pub fn export_function_symbol(module: &str, name: &str) -> String {
    format!("fermix_v1__{module}__{name}")
}

/// Deterministic exported layout size metadata symbol matching `fermix_export!`.
pub fn export_struct_size_symbol(module: &str, struct_name: &str) -> String {
    format!("fermix_v1__{module}__{struct_name}__size")
}

/// Deterministic exported layout align metadata symbol matching `fermix_export!`.
pub fn export_struct_align_symbol(module: &str, struct_name: &str) -> String {
    format!("fermix_v1__{module}__{struct_name}__align")
}

/// Deterministic exported field offset metadata symbol matching `fermix_export!`.
pub fn export_struct_field_offset_symbol(module: &str, struct_name: &str, field: &str) -> String {
    format!("fermix_v1__{module}__{struct_name}__offset_{field}")
}

/// Parameter descriptor for a Rust-exported function in an [`ExportManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedParam {
    pub name: String,
    pub mode: MvsMode,
    pub ty: AbiType,
}

impl ExportedParam {
    pub fn let_param(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode: MvsMode::Let,
            ty,
        }
    }

    pub fn inout_param(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode: MvsMode::Inout,
            ty,
        }
    }

    pub fn sink_param(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            mode: MvsMode::Sink,
            ty,
        }
    }
}

/// Function descriptor for a Rust-exported function in an [`ExportManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFn {
    pub name: String,
    pub params: Vec<ExportedParam>,
    pub return_ty: AbiType,
}

/// Complete manifest of Rust structs and functions exported via `fermix_export!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportManifest {
    pub module: String,
    pub abi_version: AbiVersion,
    pub structs: Vec<StructDef>,
    pub functions: Vec<ExportedFn>,
}

/// Emits `.fmx` `extern "C"` declarations matching a Rust crate using `fermix_export!`.
pub fn emit_fermix_extern_declarations(
    manifest: &ExportManifest,
    target: &TargetAbi,
) -> Result<String, LayoutError> {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(
        out,
        "// Auto-generated Fermix extern \"C\" declarations for Rust module `{}` (ABI {})",
        manifest.module, manifest.abi_version
    );
    let _ = writeln!(
        out,
        "export module {} abi(\"{}\");",
        manifest.module.replace("::", "."),
        manifest.abi_version
    );
    let _ = writeln!(out);

    for def in &manifest.structs {
        if def.resilience != StructResilience::Frozen {
            return Err(LayoutError::ResilientTypeNotInlineable {
                struct_name: def.name.clone(),
                detail: "Rust #[repr(C)] exported structs must be `frozen`".to_string(),
            });
        }
        let layout = compute_frozen_layout(def, target)?;
        let _ = writeln!(
            out,
            "// Layout: size = {}, align = {}",
            layout.size, layout.align
        );
        let _ = writeln!(out, "pub frozen struct {} {{", def.name);
        for field in &def.fields {
            let vis = match field.visibility {
                FieldVisibility::Public => "pub ",
                FieldVisibility::Private => "",
            };
            let _ = writeln!(
                out,
                "    {vis}{}: {},",
                field.name,
                fermix_type_name(&field.ty)
            );
        }
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "extern \"C\" {{");
    for def in &manifest.structs {
        let size_sym = export_struct_size_symbol(&manifest.module, &def.name);
        let align_sym = export_struct_align_symbol(&manifest.module, &def.name);
        let _ = writeln!(out, "    @link_name(\"{size_sym}\")");
        let _ = writeln!(out, "    pub fn {}_size() -> usize;", def.name);
        let _ = writeln!(out, "    @link_name(\"{align_sym}\")");
        let _ = writeln!(out, "    pub fn {}_align() -> usize;", def.name);
        for field in &def.fields {
            let off_sym =
                export_struct_field_offset_symbol(&manifest.module, &def.name, &field.name);
            let _ = writeln!(out, "    @link_name(\"{off_sym}\")");
            let _ = writeln!(
                out,
                "    pub fn {}_offset_{}() -> usize;",
                def.name, field.name
            );
        }
    }

    for func in &manifest.functions {
        let sym = export_function_symbol(&manifest.module, &func.name);
        let params: Vec<String> = func
            .params
            .iter()
            .map(|p| {
                format!(
                    "{} {}: {}",
                    p.mode.fermix_keyword(),
                    p.name,
                    fermix_type_name(&p.ty)
                )
            })
            .collect();
        let ret = fermix_type_name(&func.return_ty);
        let _ = writeln!(out, "    @link_name(\"{sym}\")");
        let _ = writeln!(
            out,
            "    pub fn {}({}) -> {};",
            func.name,
            params.join(", "),
            ret
        );
    }
    let _ = writeln!(out, "}}");

    Ok(out)
}

/// Emits an ISO C23 `.h` header matching a Rust crate using `fermix_export!`,
/// including compile-time `_Static_assert` layout verification.
pub fn emit_c23_header(
    manifest: &ExportManifest,
    target: &TargetAbi,
) -> Result<String, LayoutError> {
    let guard = format!(
        "FERMIX_RUST_EXPORT_{}_H",
        manifest
            .module
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
    );

    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "#ifndef {guard}");
    let _ = writeln!(out, "#define {guard}");
    let _ = writeln!(out);
    let _ = writeln!(out, "#include <stddef.h>");
    let _ = writeln!(out, "#include <stdint.h>");
    let _ = writeln!(out, "#include <stdbool.h>");
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "extern \"C\" {{");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);

    for def in &manifest.structs {
        if def.resilience != StructResilience::Frozen {
            return Err(LayoutError::ResilientTypeNotInlineable {
                struct_name: def.name.clone(),
                detail: "Rust #[repr(C)] exported structs must be `frozen`".to_string(),
            });
        }
        let layout = compute_frozen_layout(def, target)?;
        let _ = writeln!(out, "typedef struct {} {{", def.name);
        for field in &def.fields {
            let c_decl = c23_field_decl(&field.name, &field.ty);
            let _ = writeln!(out, "    {c_decl};");
        }
        let _ = writeln!(out, "}} {};", def.name);
        let _ = writeln!(
            out,
            "_Static_assert(sizeof({}) == {}, \"size mismatch for {}\");",
            def.name, layout.size, def.name
        );
        let _ = writeln!(
            out,
            "_Static_assert(_Alignof({}) == {}, \"align mismatch for {}\");",
            def.name, layout.align, def.name
        );
        for field in &layout.fields {
            let _ = writeln!(
                out,
                "_Static_assert(offsetof({}, {}) == {}, \"offset mismatch for {}.{}\");",
                def.name, field.name, field.offset, def.name, field.name
            );
        }
        let _ = writeln!(out);

        let size_sym = export_struct_size_symbol(&manifest.module, &def.name);
        let align_sym = export_struct_align_symbol(&manifest.module, &def.name);
        let _ = writeln!(out, "extern size_t {size_sym}(void);");
        let _ = writeln!(out, "extern size_t {align_sym}(void);");
        for field in &def.fields {
            let off_sym =
                export_struct_field_offset_symbol(&manifest.module, &def.name, &field.name);
            let _ = writeln!(out, "extern size_t {off_sym}(void);");
        }
        let _ = writeln!(out);
    }

    for func in &manifest.functions {
        let sym = export_function_symbol(&manifest.module, &func.name);
        let ret = c23_type_name(&func.return_ty);
        let params: Vec<String> = if func.params.is_empty() {
            vec!["void".to_string()]
        } else {
            func.params
                .iter()
                .map(|p| {
                    let base = c23_type_name(&p.ty);
                    match p.mode {
                        MvsMode::Let => format!("const {base}* {}", p.name),
                        MvsMode::Inout => format!("{base}* {}", p.name),
                        MvsMode::Sink => format!("{base} {}", p.name),
                    }
                })
                .collect()
        };
        let _ = writeln!(out, "extern {ret} {sym}({});", params.join(", "));
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(out, "#endif /* {guard} */");

    Ok(out)
}

fn fermix_type_name(ty: &AbiType) -> String {
    match ty {
        AbiType::Primitive(p) => p.abi_tag().to_string(),
        AbiType::Ptr => "*mut u8".to_string(),
        AbiType::Slice(elem) => format!("Slice[{}]", fermix_type_name(elem)),
        AbiType::Result { ok, err } => {
            format!("{} ! {}", fermix_type_name(ok), fermix_type_name(err))
        }
        AbiType::Array { elem, len } => format!("[{}; {len}]", fermix_type_name(elem)),
        AbiType::FrozenStruct(layout) => layout.name.clone(),
        AbiType::Enum(layout) => layout.name.clone(),
        AbiType::ResilientRef { name, .. } => name.clone(),
    }
}

fn c23_type_name(ty: &AbiType) -> String {
    match ty {
        AbiType::Primitive(p) => match p {
            PrimitiveType::Unit => "void".to_string(),
            PrimitiveType::Bool => "bool".to_string(),
            PrimitiveType::I8 => "int8_t".to_string(),
            PrimitiveType::U8 => "uint8_t".to_string(),
            PrimitiveType::I16 => "int16_t".to_string(),
            PrimitiveType::U16 => "uint16_t".to_string(),
            PrimitiveType::I32 => "int32_t".to_string(),
            PrimitiveType::U32 => "uint32_t".to_string(),
            PrimitiveType::I64 => "int64_t".to_string(),
            PrimitiveType::U64 => "uint64_t".to_string(),
            PrimitiveType::Isize => "ptrdiff_t".to_string(),
            PrimitiveType::Usize => "size_t".to_string(),
            PrimitiveType::F32 => "float".to_string(),
            PrimitiveType::F64 => "double".to_string(),
        },
        AbiType::Ptr => "void*".to_string(),
        AbiType::FrozenStruct(layout) => layout.name.clone(),
        AbiType::Enum(layout) => layout.name.clone(),
        AbiType::ResilientRef { .. } => "void*".to_string(),
        AbiType::Array { elem, .. } => format!("{}*", c23_type_name(elem)),
        AbiType::Slice(_) | AbiType::Result { .. } => "void*".to_string(),
    }
}

fn c23_field_decl(name: &str, ty: &AbiType) -> String {
    match ty {
        AbiType::Array { elem, len } => format!("{} {name}[{len}]", c23_type_name(elem)),
        other => format!("{} {name}", c23_type_name(other)),
    }
}
