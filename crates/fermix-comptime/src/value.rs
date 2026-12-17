//! Compile-time values, type reflection metadata, and literal parsing.

use crate::error::ComptimeError;
use fermix_syntax::Span;
use fermix_syntax::ast::{Attribute, LayoutModifier, StructDecl, TypeExpr};
use std::fmt;

/// Metadata for a single reflected struct field (`T.fields[i]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectedField {
    pub index: usize,
    pub name: String,
    pub ty: TypeExpr,
    pub is_pub: bool,
    pub attrs: Vec<Attribute>,
    pub span: Span,
}

/// Complete compile-time reflection record for a Fermix `struct`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructReflection {
    pub name: String,
    pub layout: LayoutModifier,
    pub fields: Vec<ReflectedField>,
    pub span: Span,
}

impl StructReflection {
    /// Builds a [`StructReflection`] directly from a parsed `fermix_syntax::ast::StructDecl`.
    pub fn from_decl(decl: &StructDecl) -> Self {
        let fields = decl
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| ReflectedField {
                index,
                name: field.name.name.clone(),
                ty: field.ty.clone(),
                is_pub: field.is_pub,
                attrs: field.attrs.clone(),
                span: field.span,
            })
            .collect();
        Self {
            name: decl.name.name.clone(),
            layout: decl.layout,
            fields,
            span: decl.span,
        }
    }

    /// Returns the number of fields on this struct.
    pub fn field_count(&self) -> usize {
        self.fields.len()
    }

    /// Looks up a field by name.
    pub fn field(&self, name: &str) -> Option<&ReflectedField> {
        self.fields.iter().find(|f| f.name == name)
    }
}

/// Runtime value inside the deterministic `comptime` evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComptimeValue {
    /// Arbitrary-width signed compile-time integer.
    Int(i128),
    /// Compile-time boolean.
    Bool(bool),
    /// Compile-time string.
    Str(String),
    /// Compile-time Unicode scalar character.
    Char(char),
    /// Unit value `()`.
    Unit,
    /// Reflected struct type metadata (supports `.fields`, `.name`, `.is_frozen`).
    StructType(StructReflection),
    /// Reflected field list (`T.fields`, supports `.len`, indexing, and `comptime for`).
    FieldList(Vec<ReflectedField>),
    /// Single reflected field metadata (supports `.name`, `.index`, `.is_pub`, `.ty`).
    FieldMeta(ReflectedField),
    /// First-class AST type expression.
    Type(TypeExpr),
    /// Generated `StructDecl` produced by a compile-time type constructor such as `SoA(T, N)`.
    GeneratedStruct(Box<StructDecl>),
}

impl ComptimeValue {
    /// Returns a human-readable type name for diagnostics.
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Int(_) => "int",
            Self::Bool(_) => "bool",
            Self::Str(_) => "str",
            Self::Char(_) => "char",
            Self::Unit => "unit",
            Self::StructType(_) => "Type(struct)",
            Self::FieldList(_) => "FieldList",
            Self::FieldMeta(_) => "FieldMeta",
            Self::Type(_) => "Type",
            Self::GeneratedStruct(_) => "GeneratedStruct",
        }
    }

    /// Extracts an integer or returns a structured type mismatch error.
    pub fn as_int(&self, span: Span) -> Result<i128, ComptimeError> {
        match self {
            Self::Int(v) => Ok(*v),
            other => Err(ComptimeError::TypeMismatch {
                expected: "int",
                found: other.type_name().to_string(),
                span,
            }),
        }
    }

    /// Extracts a boolean or returns a structured type mismatch error.
    pub fn as_bool(&self, span: Span) -> Result<bool, ComptimeError> {
        match self {
            Self::Bool(v) => Ok(*v),
            other => Err(ComptimeError::TypeMismatch {
                expected: "bool",
                found: other.type_name().to_string(),
                span,
            }),
        }
    }

    /// Extracts a non-negative `usize` capacity/index or returns an error.
    pub fn as_usize(&self, span: Span) -> Result<usize, ComptimeError> {
        let raw = self.as_int(span)?;
        usize::try_from(raw).map_err(|_| ComptimeError::TypeMismatch {
            expected: "non-negative usize",
            found: format!("int({raw})"),
            span,
        })
    }
}

impl fmt::Display for ComptimeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(v) => write!(f, "{v}"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Str(s) => write!(f, "{s:?}"),
            Self::Char(c) => write!(f, "{c:?}"),
            Self::Unit => write!(f, "()"),
            Self::StructType(meta) => write!(f, "struct {}", meta.name),
            Self::FieldList(fields) => write!(f, "FieldList(len={})", fields.len()),
            Self::FieldMeta(field) => write!(f, "Field({})", field.name),
            Self::Type(ty) => write!(f, "Type({ty:?})"),
            Self::GeneratedStruct(decl) => write!(f, "GeneratedStruct({})", decl.name.name),
        }
    }
}

/// Parses a Fermix integer literal token text (supporting `0x`, `0b`, `0o`, `_`, and type suffixes)
/// into `i128`.
pub fn parse_int_literal(raw: &str, span: Span) -> Result<i128, ComptimeError> {
    let stripped = strip_int_suffix(raw);
    let cleaned: String = stripped.chars().filter(|&c| c != '_').collect();
    if cleaned.is_empty() {
        return Err(ComptimeError::InvalidIntLiteral {
            raw: raw.to_string(),
            span,
        });
    }

    let (radix, digits) = if let Some(rest) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        (16, rest)
    } else if let Some(rest) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        (2, rest)
    } else if let Some(rest) = cleaned
        .strip_prefix("0o")
        .or_else(|| cleaned.strip_prefix("0O"))
    {
        (8, rest)
    } else {
        (10, cleaned.as_str())
    };

    if digits.is_empty() {
        return Err(ComptimeError::InvalidIntLiteral {
            raw: raw.to_string(),
            span,
        });
    }

    i128::from_str_radix(digits, radix).map_err(|_| ComptimeError::InvalidIntLiteral {
        raw: raw.to_string(),
        span,
    })
}

fn strip_int_suffix(raw: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "i128", "u128", "isize", "usize", "i64", "u64", "i32", "u32", "i16", "u16", "i8", "u8",
    ];
    for suffix in SUFFIXES {
        if let Some(prefix) = raw.strip_suffix(suffix) {
            return prefix;
        }
    }
    raw
}
