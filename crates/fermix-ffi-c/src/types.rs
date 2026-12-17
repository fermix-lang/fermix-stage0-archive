//! Shared types, C/Fermix type mappings, diagnostics, and FFI IR definitions.

use std::collections::BTreeMap;
use std::fmt;

use fermix_abi::{
    AbiType, AbiVersion, FieldDef, FieldVisibility, FrozenStructLayout, LayoutError, PrimitiveType,
    StructDef, StructResilience, TargetAbi, compute_frozen_layout,
};

/// Severity of an FFI import/export diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    Warning,
    Error,
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Warning => f.write_str("warning"),
            Self::Error => f.write_str("error"),
        }
    }
}

/// Non-fatal or fatal diagnostic produced while parsing C headers or generating bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfiDiagnostic {
    pub severity: DiagnosticSeverity,
    /// 1-based source line number.
    pub line: usize,
    /// 1-based source column number.
    pub col: usize,
    pub message: String,
}

impl FfiDiagnostic {
    pub fn warning(line: usize, col: usize, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            line,
            col,
            message: message.into(),
        }
    }

    pub fn error(line: usize, col: usize, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            line,
            col,
            message: message.into(),
        }
    }
}

impl fmt::Display for FfiDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.severity, self.line, self.col, self.message
        )
    }
}

/// Representation of a parsed C11/C23 type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CType {
    Void,
    Bool,
    Char,
    Int8,
    UInt8,
    Int16,
    UInt16,
    Int32,
    UInt32,
    Int64,
    UInt64,
    SizeT,
    SSizeT,
    Float,
    Double,
    /// User-defined struct, enum, or typedef name.
    Named(String),
    /// Pointer type (`const T*` or `T*`).
    Pointer {
        pointee: Box<CType>,
        is_const: bool,
    },
    /// Fixed-length C array (`T[N]`).
    Array {
        elem: Box<CType>,
        len: usize,
    },
}

impl CType {
    /// Converts this C type into canonical Fermix type syntax.
    pub fn to_fermix_type(&self) -> String {
        match self {
            Self::Void => "unit".to_string(),
            Self::Bool => "bool".to_string(),
            Self::Char | Self::Int8 => "i8".to_string(),
            Self::UInt8 => "u8".to_string(),
            Self::Int16 => "i16".to_string(),
            Self::UInt16 => "u16".to_string(),
            Self::Int32 => "i32".to_string(),
            Self::UInt32 => "u32".to_string(),
            Self::Int64 => "i64".to_string(),
            Self::UInt64 => "u64".to_string(),
            Self::SizeT => "usize".to_string(),
            Self::SSizeT => "isize".to_string(),
            Self::Float => "f32".to_string(),
            Self::Double => "f64".to_string(),
            Self::Named(name) => name.clone(),
            Self::Pointer { pointee, is_const } => {
                let inner = match pointee.as_ref() {
                    Self::Void => "u8".to_string(),
                    other => other.to_fermix_type(),
                };
                if *is_const {
                    format!("*{inner}")
                } else {
                    format!("*var {inner}")
                }
            }
            Self::Array { elem, len } => format!("[{}; {len}]", elem.to_fermix_type()),
        }
    }

    /// Formats a C function parameter using idiomatic Fermix passing modes:
    /// - `const T*` (non-void) -> `let <name>: *T`
    /// - `const void*` -> `let <name>: *u8`
    /// - `T*` (mutable concrete non-void, non-pointer, non-array `T`) -> `inout <name>: T`
    /// - `void*` or multi-level mutable pointers -> `<name>: *var ...`
    /// - by-value `T` -> `<name>: T`
    pub fn format_fermix_param(&self, name: &str) -> String {
        match self {
            Self::Pointer {
                pointee,
                is_const: true,
            } => {
                let inner = match pointee.as_ref() {
                    Self::Void => "u8".to_string(),
                    other => other.to_fermix_type(),
                };
                format!("let {name}: *{inner}")
            }
            Self::Pointer {
                pointee,
                is_const: false,
            } => match pointee.as_ref() {
                Self::Void | Self::Pointer { .. } | Self::Array { .. } => {
                    format!("{name}: {}", self.to_fermix_type())
                }
                concrete => format!("inout {name}: {}", concrete.to_fermix_type()),
            },
            other => format!("{name}: {}", other.to_fermix_type()),
        }
    }

    /// Converts this C type into a `fermix_abi::AbiType` for deterministic layout calculation.
    pub fn to_abi_type(
        &self,
        typedefs: &BTreeMap<String, CType>,
        known_structs: &BTreeMap<String, FrozenStructLayout>,
        known_enums: &[String],
    ) -> Option<AbiType> {
        match self {
            Self::Void => Some(AbiType::Primitive(PrimitiveType::Unit)),
            Self::Bool => Some(AbiType::Primitive(PrimitiveType::Bool)),
            Self::Char | Self::Int8 => Some(AbiType::Primitive(PrimitiveType::I8)),
            Self::UInt8 => Some(AbiType::Primitive(PrimitiveType::U8)),
            Self::Int16 => Some(AbiType::Primitive(PrimitiveType::I16)),
            Self::UInt16 => Some(AbiType::Primitive(PrimitiveType::U16)),
            Self::Int32 => Some(AbiType::Primitive(PrimitiveType::I32)),
            Self::UInt32 => Some(AbiType::Primitive(PrimitiveType::U32)),
            Self::Int64 => Some(AbiType::Primitive(PrimitiveType::I64)),
            Self::UInt64 => Some(AbiType::Primitive(PrimitiveType::U64)),
            Self::SizeT => Some(AbiType::Primitive(PrimitiveType::Usize)),
            Self::SSizeT => Some(AbiType::Primitive(PrimitiveType::Isize)),
            Self::Float => Some(AbiType::Primitive(PrimitiveType::F32)),
            Self::Double => Some(AbiType::Primitive(PrimitiveType::F64)),
            Self::Pointer { .. } => Some(AbiType::Ptr),
            Self::Array { elem, len } => {
                let inner = elem.to_abi_type(typedefs, known_structs, known_enums)?;
                Some(AbiType::Array {
                    elem: Box::new(inner),
                    len: *len,
                })
            }
            Self::Named(name) => {
                if let Some(layout) = known_structs.get(name) {
                    return Some(AbiType::FrozenStruct(layout.clone()));
                }
                if known_enums.iter().any(|e| e == name) {
                    return Some(AbiType::Primitive(PrimitiveType::I32));
                }
                if let Some(resolved) = typedefs.get(name) {
                    return resolved.to_abi_type(typedefs, known_structs, known_enums);
                }
                None
            }
        }
    }
}

/// Value of an imported C `#define` constant.
#[derive(Debug, Clone, PartialEq)]
pub enum CConstValue {
    Int(i128),
    Float(f64),
    Str(String),
}

/// Parsed `#define` constant declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct CConstDecl {
    pub name: String,
    pub value: CConstValue,
    pub raw_literal: String,
}

/// Parsed C struct field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CFieldDecl {
    pub name: String,
    pub ty: CType,
}

/// Parsed C `struct` or `typedef struct` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CStructDecl {
    /// Tag name (e.g., `struct Point` -> `"Point"`, may be empty for anonymous typedef struct).
    pub tag: Option<String>,
    /// Typedef alias name (e.g., `typedef struct ... Point;` -> `Some("Point")`).
    pub alias: Option<String>,
    pub fields: Vec<CFieldDecl>,
    /// True for forward declarations (`struct Foo;`) without a body.
    pub is_opaque: bool,
}

impl CStructDecl {
    /// Returns the preferred public name for this struct (alias if present, otherwise tag).
    pub fn effective_name(&self) -> &str {
        self.alias
            .as_deref()
            .or(self.tag.as_deref())
            .unwrap_or("AnonymousStruct")
    }
}

/// Parsed C enum enumerator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CEnumVariant {
    pub name: String,
    pub value: Option<i64>,
}

/// Parsed C `enum` or `typedef enum` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CEnumDecl {
    pub tag: Option<String>,
    pub alias: Option<String>,
    pub variants: Vec<CEnumVariant>,
}

impl CEnumDecl {
    /// Returns the preferred public name for this enum.
    pub fn effective_name(&self) -> &str {
        self.alias
            .as_deref()
            .or(self.tag.as_deref())
            .unwrap_or("AnonymousEnum")
    }
}

/// Parsed C `typedef <target> <alias>;` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CTypedefDecl {
    pub alias: String,
    pub target: CType,
}

/// Parsed C function parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CParamDecl {
    pub name: String,
    pub ty: CType,
}

/// Parsed C function prototype.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CFunctionDecl {
    pub name: String,
    pub params: Vec<CParamDecl>,
    pub ret: CType,
    pub is_variadic: bool,
    pub is_extern: bool,
}

/// Structured IR produced by parsing a C11/C23 header file.
#[derive(Debug, Clone, PartialEq)]
pub struct CModule {
    pub name: String,
    pub constants: Vec<CConstDecl>,
    pub structs: Vec<CStructDecl>,
    pub enums: Vec<CEnumDecl>,
    pub typedefs: Vec<CTypedefDecl>,
    pub functions: Vec<CFunctionDecl>,
    pub diagnostics: Vec<FfiDiagnostic>,
}

impl CModule {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            constants: Vec::new(),
            structs: Vec::new(),
            enums: Vec::new(),
            typedefs: Vec::new(),
            functions: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Computes deterministic `fermix-abi` `FrozenStructLayout`s for all concrete parsed structs
    /// in declaration order.
    pub fn compute_struct_layouts(
        &self,
        target: &TargetAbi,
    ) -> Result<BTreeMap<String, FrozenStructLayout>, LayoutError> {
        let typedef_map: BTreeMap<String, CType> = self
            .typedefs
            .iter()
            .map(|t| (t.alias.clone(), t.target.clone()))
            .collect();
        let enum_names: Vec<String> = self
            .enums
            .iter()
            .map(|e| e.effective_name().to_string())
            .collect();

        let mut layouts = BTreeMap::new();
        for s in &self.structs {
            if s.is_opaque {
                continue;
            }
            let name = s.effective_name().to_string();
            let mut abi_fields = Vec::with_capacity(s.fields.len());
            for field in &s.fields {
                let abi_ty = field
                    .ty
                    .to_abi_type(&typedef_map, &layouts, &enum_names)
                    .ok_or_else(|| LayoutError::ResilientTypeNotInlineable {
                        struct_name: name.clone(),
                        detail: format!(
                            "unresolved field type `{}` for field `{}`",
                            field.ty.to_fermix_type(),
                            field.name
                        ),
                    })?;
                abi_fields.push(FieldDef {
                    name: field.name.clone(),
                    ty: abi_ty,
                    visibility: FieldVisibility::Public,
                });
            }
            let def = StructDef {
                module: self.name.clone(),
                name: name.clone(),
                resilience: StructResilience::Frozen,
                fields: abi_fields,
            };
            let layout = compute_frozen_layout(&def, target)?;
            layouts.insert(name, layout);
        }
        Ok(layouts)
    }
}

/// Parameter passing mode when exporting a Fermix function to a C23 header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamPassMode {
    /// Passed directly by value (`T param`).
    ByValue,
    /// Passed as an immutable pointer (`const T* param`, Fermix `let` borrow / const ptr).
    ConstPtr,
    /// Passed as an exclusive mutable pointer (`T* param`, Fermix `inout` projection).
    MutPtr,
    /// Passed as a zero-copy read-only C23 slice pair (`const T *name_ptr, size_t name_len`).
    ConstSlicePtrLen,
    /// Passed as a zero-copy mutable C23 slice pair (`T *name_ptr, size_t name_len`).
    MutSlicePtrLen,
}

/// Single parameter specification for a Fermix function exported to C23.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedParam {
    pub name: String,
    pub ty: AbiType,
    pub pass_mode: ParamPassMode,
}

impl ExportedParam {
    pub fn by_value(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            pass_mode: ParamPassMode::ByValue,
        }
    }

    pub fn const_ptr(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            pass_mode: ParamPassMode::ConstPtr,
        }
    }

    pub fn mut_ptr(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            pass_mode: ParamPassMode::MutPtr,
        }
    }

    pub fn const_slice_ptr_len(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            pass_mode: ParamPassMode::ConstSlicePtrLen,
        }
    }

    pub fn mut_slice_ptr_len(name: impl Into<String>, ty: AbiType) -> Self {
        Self {
            name: name.into(),
            ty,
            pass_mode: ParamPassMode::MutSlicePtrLen,
        }
    }
}

/// Specification of a Fermix function to export into a C23/C++23 header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFn {
    /// Module path (e.g. `"geometry"` or `"std::math"`).
    pub module: String,
    /// Logical Fermix function name.
    pub name: String,
    /// Optional explicit unmangled C symbol name (e.g. `extern "C"` export).
    /// When `None`, the symbol is deterministically mangled via `fermix_abi::mangle_symbol`.
    pub c_symbol: Option<String>,
    pub params: Vec<ExportedParam>,
    pub ret: AbiType,
    pub doc: Option<String>,
}

impl ExportedFn {
    /// Creates an exported function that uses Fermix's deterministic ABI symbol mangling.
    pub fn mangled(
        module: impl Into<String>,
        name: impl Into<String>,
        params: Vec<ExportedParam>,
        ret: AbiType,
    ) -> Self {
        Self {
            module: module.into(),
            name: name.into(),
            c_symbol: None,
            params,
            ret,
            doc: None,
        }
    }

    /// Creates an exported function with an explicit unmangled C symbol name.
    pub fn extern_c(
        module: impl Into<String>,
        name: impl Into<String>,
        params: Vec<ExportedParam>,
        ret: AbiType,
    ) -> Self {
        let name_str = name.into();
        Self {
            module: module.into(),
            c_symbol: Some(name_str.clone()),
            name: name_str,
            params,
            ret,
            doc: None,
        }
    }

    /// Attaches a documentation comment emitted above the C prototype.
    pub fn with_doc(mut self, doc: impl Into<String>) -> Self {
        self.doc = Some(doc.into());
        self
    }
}

/// Target ISO C standard for exported C headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CHeaderStandard {
    #[default]
    C23,
    C99,
    C89,
}

/// Configuration for generating a C23/C++23 (or C99/C89) header from Fermix ABI definitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CHeaderConfig {
    pub module_name: String,
    pub abi_version: AbiVersion,
    pub target: TargetAbi,
    /// Whether to emit `_Static_assert(sizeof(...) == ...)` and `offsetof(...)` checks.
    pub emit_static_asserts: bool,
    /// Whether to always emit the `fermix_vwt_t` struct definition even if no resilient structs exist.
    pub always_emit_vwt_typedef: bool,
    /// Target ISO C standard (`C23`, `C99`, `C89`).
    pub c_std: CHeaderStandard,
    /// Whether the header targets a freestanding bare-metal environment.
    pub freestanding: bool,
}

impl CHeaderConfig {
    pub fn new(module_name: impl Into<String>, target: TargetAbi) -> Self {
        Self {
            module_name: module_name.into(),
            abi_version: AbiVersion::V1_0,
            target,
            emit_static_asserts: true,
            always_emit_vwt_typedef: false,
            c_std: CHeaderStandard::C23,
            freestanding: false,
        }
    }

    pub fn with_abi_version(mut self, version: AbiVersion) -> Self {
        self.abi_version = version;
        self
    }

    pub fn with_c_std(mut self, c_std: CHeaderStandard) -> Self {
        self.c_std = c_std;
        if c_std != CHeaderStandard::C23 {
            self.emit_static_asserts = false;
        }
        self
    }

    pub fn with_freestanding(mut self, freestanding: bool) -> Self {
        self.freestanding = freestanding;
        self
    }
}
