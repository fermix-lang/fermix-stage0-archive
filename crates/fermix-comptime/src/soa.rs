//! Type reflection over `fermix_syntax::ast::StructDecl` and automatic
//! Structure-of-Arrays (`SoA`) layout generation.

use crate::error::ComptimeError;
use crate::value::StructReflection;
use fermix_syntax::Span;
use fermix_syntax::ast::{
    Expr, ExprKind, FieldDecl, Ident, ItemKind, LayoutModifier, Literal, ModuleFile, StructDecl,
    TypeExpr, TypeKind,
};
use std::collections::BTreeMap;

/// Extracts compile-time reflection metadata from a parsed [`StructDecl`].
pub fn reflect_struct(decl: &StructDecl) -> StructReflection {
    StructReflection::from_decl(decl)
}

/// Extracts reflection metadata for all structs in a parsed [`ModuleFile`] in deterministic name order.
pub fn reflect_module_structs(module: &ModuleFile) -> BTreeMap<String, StructReflection> {
    let mut map = BTreeMap::new();
    for item in &module.items {
        if let ItemKind::Struct(decl) = &item.kind {
            map.insert(decl.name.name.clone(), StructReflection::from_decl(decl));
        }
    }
    map
}

/// Expands a `frozen struct` (e.g. `Particle { x: f32, y: f32, vx: f32, vy: f32 }`) into a new
/// `frozen struct` named `<StructName>SoA_<Count>` where every field's type `field_ty` becomes
/// a contiguous fixed-length array `[field_ty; Count]` (representing `[Count]field_ty` in Fermix AST),
/// preserving exact field names, visibility, attributes, and declaration order.
pub fn expand_soa_struct(source: &StructDecl, count: usize) -> Result<StructDecl, ComptimeError> {
    let generated_name = format!("{}SoA_{count}", source.name.name);
    expand_soa_struct_named(source, generated_name, count)
}

/// Same as [`expand_soa_struct`], but allows specifying a custom name for the generated struct.
pub fn expand_soa_struct_named(
    source: &StructDecl,
    generated_name: impl Into<String>,
    count: usize,
) -> Result<StructDecl, ComptimeError> {
    if source.layout != LayoutModifier::Frozen {
        let found_layout = match source.layout {
            LayoutModifier::Default => "default (non-frozen)",
            LayoutModifier::Resilient => "resilient",
            LayoutModifier::Frozen => "frozen",
        };
        return Err(ComptimeError::NonFrozenStructForSoa {
            struct_name: source.name.name.clone(),
            found_layout,
            span: source.span,
        });
    }

    if count == 0 {
        return Err(ComptimeError::InvalidCapacity {
            construct: "SoA",
            cap: count,
            reason: "element count must be greater than 0",
            span: source.span,
        });
    }

    if source.fields.is_empty() {
        return Err(ComptimeError::EmptyStructForSoa {
            struct_name: source.name.name.clone(),
            span: source.span,
        });
    }

    let name = generated_name.into();
    if !is_valid_ident(&name) {
        return Err(ComptimeError::InvalidIdentifier {
            name,
            span: source.name.span,
        });
    }

    let fields = source
        .fields
        .iter()
        .map(|field| {
            let len_expr = Expr::new(
                ExprKind::Literal(Literal::Int(count.to_string())),
                field.ty.span,
            );
            let array_ty = TypeExpr::new(
                TypeKind::Array {
                    elem: Box::new(field.ty.clone()),
                    len: Box::new(len_expr),
                },
                field.ty.span,
            );
            FieldDecl {
                attrs: field.attrs.clone(),
                is_pub: field.is_pub,
                name: field.name.clone(),
                ty: array_ty,
                span: field.span,
            }
        })
        .collect();

    Ok(StructDecl {
        layout: LayoutModifier::Frozen,
        name: Ident::new(name, source.name.span),
        generics: source.generics.clone(),
        where_clause: source.where_clause.clone(),
        fields,
        span: Span::default(),
    })
}

/// Validates that `name` is a legal Fermix identifier (`[A-Za-z_][A-Za-z0-9_]*`).
pub(crate) fn is_valid_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
