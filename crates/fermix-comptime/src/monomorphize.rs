//! Fuel-bounded generic monomorphization pass for Fermix AST modules.
//!
//! Specializes generic functions (`fn max[T](a: T, b: T) -> T`), generic structs
//! (`struct Pair[T, U] { first: T, second: U }`), and generic enums into concrete,
//! deterministically mangled items (e.g. `max__i64`, `Pair__i64_f64`) while
//! preventing infinite polymorphic recursion via an explicit instantiation budget.

use std::collections::{HashMap, HashSet, VecDeque};

use fermix_syntax::ast::{
    Block, CallArg, ConstDecl, EnumDecl, Expr, ExprKind, FieldDecl, FieldInit, FnDecl,
    GenericParam, Ident, ImplDecl, Item, ItemKind, MatchArm, ModuleFile, Param, PatField, Pattern,
    PatternKind, Stmt, StmtKind, StructDecl, TypeAliasDecl, TypeArg, TypeExpr, TypeKind, TypePath,
    VariantDecl, VariantPayload, WherePredicate, WithBinding,
};
use fermix_syntax::span::Span;

use crate::error::ComptimeError;
use crate::render::render_expr;

/// Default maximum number of concrete generic specializations allowed per module.
/// Guards against unbounded polymorphic recursion (e.g., `f::[Pair[T, T]]`).
pub const DEFAULT_MONO_FUEL_LIMIT: usize = 256;

/// Monomorphizes all generic functions, structs, and enums referenced in `module`
/// using [`DEFAULT_MONO_FUEL_LIMIT`].
pub fn monomorphize_module(module: &ModuleFile) -> Result<ModuleFile, ComptimeError> {
    monomorphize_module_with_fuel(module, DEFAULT_MONO_FUEL_LIMIT)
}

/// Monomorphizes `module` with an explicit upper bound on concrete instantiations.
pub fn monomorphize_module_with_fuel(
    module: &ModuleFile,
    max_instantiations: usize,
) -> Result<ModuleFile, ComptimeError> {
    let mut pass = Monomorphizer::new(module, max_instantiations);
    pass.run(module)
}

/// Deterministically mangles a generic base name and its concrete type arguments
/// into a valid Fermix/C identifier (e.g., `max__i64`, `Pair__i64_f64`).
pub fn mangle_generic_name(base: &str, args: &[TypeArg]) -> String {
    if args.is_empty() {
        return base.to_string();
    }
    let parts: Vec<String> = args.iter().map(mangle_type_arg).collect();
    format!("{base}__{}", parts.join("_"))
}

fn mangle_type_arg(arg: &TypeArg) -> String {
    match arg {
        TypeArg::Type(ty) => mangle_type_expr(ty),
        TypeArg::ConstExpr(expr) => sanitize_ident_segment(&render_expr(expr)),
    }
}

fn mangle_type_expr(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeKind::Path(path) => {
            let base = path
                .segments
                .last()
                .map(|s| sanitize_ident_segment(&s.name))
                .unwrap_or_else(|| "unknown".to_string());
            if path.args.is_empty() {
                base
            } else {
                mangle_generic_name(&base, &path.args)
            }
        }
        TypeKind::Slice { elem } => format!("slice_{}", mangle_type_expr(elem)),
        TypeKind::Array { elem, len } => {
            format!(
                "arr_{}_{}",
                mangle_type_expr(elem),
                sanitize_ident_segment(&render_expr(len))
            )
        }
        TypeKind::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(mangle_type_expr).collect();
            format!("tup_{}", inner.join("_"))
        }
        TypeKind::RawPtr { is_mut, target } => {
            if *is_mut {
                format!("ptr_mut_{}", mangle_type_expr(target))
            } else {
                format!("ptr_{}", mangle_type_expr(target))
            }
        }
        TypeKind::Fn { .. } => "fn".to_string(),
        TypeKind::Unit => "unit".to_string(),
        TypeKind::Error => "err".to_string(),
    }
}

fn sanitize_ident_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "anon".to_string()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone)]
enum PendingSpec {
    Struct {
        base_name: String,
        mangled_name: String,
        args: Vec<TypeArg>,
        span: Span,
    },
    Enum {
        base_name: String,
        mangled_name: String,
        args: Vec<TypeArg>,
        span: Span,
    },
    Fn {
        base_name: String,
        mangled_name: String,
        args: Vec<TypeArg>,
        span: Span,
    },
}

struct Monomorphizer {
    generic_structs: HashMap<String, Item>,
    generic_enums: HashMap<String, Item>,
    generic_fns: HashMap<String, Item>,
    queued: HashSet<String>,
    worklist: VecDeque<PendingSpec>,
    specialized_types: Vec<Item>,
    specialized_fns: Vec<Item>,
    max_instantiations: usize,
    instantiations_used: usize,
}

impl Monomorphizer {
    fn new(module: &ModuleFile, max_instantiations: usize) -> Self {
        let mut generic_structs = HashMap::new();
        let mut generic_enums = HashMap::new();
        let mut generic_fns = HashMap::new();

        for item in &module.items {
            match &item.kind {
                ItemKind::Struct(s) if !s.generics.is_empty() => {
                    generic_structs.insert(s.name.name.clone(), item.clone());
                }
                ItemKind::Enum(e) if !e.generics.is_empty() => {
                    generic_enums.insert(e.name.name.clone(), item.clone());
                }
                ItemKind::Fn(f) if !f.generics.is_empty() => {
                    generic_fns.insert(f.name.name.clone(), item.clone());
                }
                _ => {}
            }
        }

        Self {
            generic_structs,
            generic_enums,
            generic_fns,
            queued: HashSet::new(),
            worklist: VecDeque::new(),
            specialized_types: Vec::new(),
            specialized_fns: Vec::new(),
            max_instantiations,
            instantiations_used: 0,
        }
    }

    fn run(&mut self, module: &ModuleFile) -> Result<ModuleFile, ComptimeError> {
        let mut concrete_items = Vec::new();

        for item in &module.items {
            let is_generic_template = match &item.kind {
                ItemKind::Struct(s) => !s.generics.is_empty(),
                ItemKind::Enum(e) => !e.generics.is_empty(),
                ItemKind::Fn(f) => !f.generics.is_empty(),
                _ => false,
            };
            if is_generic_template {
                continue;
            }
            let rewritten = self.rewrite_item(item.clone())?;
            concrete_items.push(rewritten);
        }

        while let Some(spec) = self.worklist.pop_front() {
            self.process_specialization(spec)?;
        }

        let mut out_items = Vec::with_capacity(
            self.specialized_types.len() + concrete_items.len() + self.specialized_fns.len(),
        );
        out_items.append(&mut self.specialized_types);
        out_items.extend(concrete_items);
        out_items.append(&mut self.specialized_fns);

        Ok(ModuleFile {
            module_decl: module.module_decl.clone(),
            imports: module.imports.clone(),
            items: out_items,
            span: module.span,
        })
    }

    fn enqueue_struct(
        &mut self,
        base_name: &str,
        args: Vec<TypeArg>,
        span: Span,
    ) -> Result<String, ComptimeError> {
        let template =
            self.generic_structs
                .get(base_name)
                .ok_or_else(|| ComptimeError::UndefinedSymbol {
                    name: base_name.to_string(),
                    span,
                })?;
        let expected = match &template.kind {
            ItemKind::Struct(s) => s.generics.len(),
            _ => 0,
        };
        if args.len() != expected {
            return Err(ComptimeError::ArityMismatch {
                callee: base_name.to_string(),
                expected,
                found: args.len(),
                span,
            });
        }
        let mangled = mangle_generic_name(base_name, &args);
        if self.queued.insert(mangled.clone()) {
            self.worklist.push_back(PendingSpec::Struct {
                base_name: base_name.to_string(),
                mangled_name: mangled.clone(),
                args,
                span,
            });
        }
        Ok(mangled)
    }

    fn enqueue_enum(
        &mut self,
        base_name: &str,
        args: Vec<TypeArg>,
        span: Span,
    ) -> Result<String, ComptimeError> {
        let template =
            self.generic_enums
                .get(base_name)
                .ok_or_else(|| ComptimeError::UndefinedSymbol {
                    name: base_name.to_string(),
                    span,
                })?;
        let expected = match &template.kind {
            ItemKind::Enum(e) => e.generics.len(),
            _ => 0,
        };
        if args.len() != expected {
            return Err(ComptimeError::ArityMismatch {
                callee: base_name.to_string(),
                expected,
                found: args.len(),
                span,
            });
        }
        let mangled = mangle_generic_name(base_name, &args);
        if self.queued.insert(mangled.clone()) {
            self.worklist.push_back(PendingSpec::Enum {
                base_name: base_name.to_string(),
                mangled_name: mangled.clone(),
                args,
                span,
            });
        }
        Ok(mangled)
    }

    fn enqueue_fn(
        &mut self,
        base_name: &str,
        args: Vec<TypeArg>,
        span: Span,
    ) -> Result<String, ComptimeError> {
        let template =
            self.generic_fns
                .get(base_name)
                .ok_or_else(|| ComptimeError::UndefinedSymbol {
                    name: base_name.to_string(),
                    span,
                })?;
        let expected = match &template.kind {
            ItemKind::Fn(f) => f.generics.len(),
            _ => 0,
        };
        if args.len() != expected {
            return Err(ComptimeError::ArityMismatch {
                callee: base_name.to_string(),
                expected,
                found: args.len(),
                span,
            });
        }
        let mangled = mangle_generic_name(base_name, &args);
        if self.queued.insert(mangled.clone()) {
            self.worklist.push_back(PendingSpec::Fn {
                base_name: base_name.to_string(),
                mangled_name: mangled.clone(),
                args,
                span,
            });
        }
        Ok(mangled)
    }

    fn consume_fuel(&mut self, span: Span) -> Result<(), ComptimeError> {
        if self.instantiations_used >= self.max_instantiations {
            return Err(ComptimeError::FuelExhausted {
                limit: self.max_instantiations as u64,
                steps_used: self.instantiations_used as u64,
                span,
            });
        }
        self.instantiations_used += 1;
        Ok(())
    }

    fn process_specialization(&mut self, spec: PendingSpec) -> Result<(), ComptimeError> {
        match spec {
            PendingSpec::Struct {
                base_name,
                mangled_name,
                args,
                span,
            } => {
                self.consume_fuel(span)?;
                let mut item = self.generic_structs[&base_name].clone();
                if let ItemKind::Struct(ref mut s) = item.kind {
                    let subst = build_subst_map(&s.generics, &args);
                    s.name.name = mangled_name;
                    s.generics.clear();
                    *s = substitute_struct(s.clone(), &subst);
                }
                let rewritten = self.rewrite_item(item)?;
                self.specialized_types.push(rewritten);
            }
            PendingSpec::Enum {
                base_name,
                mangled_name,
                args,
                span,
            } => {
                self.consume_fuel(span)?;
                let mut item = self.generic_enums[&base_name].clone();
                if let ItemKind::Enum(ref mut e) = item.kind {
                    let subst = build_subst_map(&e.generics, &args);
                    e.name.name = mangled_name;
                    e.generics.clear();
                    *e = substitute_enum(e.clone(), &subst);
                }
                let rewritten = self.rewrite_item(item)?;
                self.specialized_types.push(rewritten);
            }
            PendingSpec::Fn {
                base_name,
                mangled_name,
                args,
                span,
            } => {
                self.consume_fuel(span)?;
                let mut item = self.generic_fns[&base_name].clone();
                if let ItemKind::Fn(ref mut f) = item.kind {
                    let subst = build_subst_map(&f.generics, &args);
                    f.name.name = mangled_name;
                    f.generics.clear();
                    *f = substitute_fn(f.clone(), &subst);
                }
                let rewritten = self.rewrite_item(item)?;
                self.specialized_fns.push(rewritten);
            }
        }
        Ok(())
    }

    fn rewrite_item(&mut self, mut item: Item) -> Result<Item, ComptimeError> {
        item.kind = match item.kind {
            ItemKind::Fn(f) => ItemKind::Fn(self.rewrite_fn(f)?),
            ItemKind::Subscript(mut s) => {
                for p in &mut s.params {
                    p.ty = self.rewrite_type(p.ty.clone())?;
                }
                s.yield_type = self.rewrite_type(s.yield_type)?;
                s.body = match s.body {
                    Some(b) => Some(self.rewrite_block(b)?),
                    None => None,
                };
                ItemKind::Subscript(s)
            }
            ItemKind::Struct(s) => ItemKind::Struct(self.rewrite_struct(s)?),
            ItemKind::Enum(e) => ItemKind::Enum(self.rewrite_enum(e)?),
            ItemKind::Impl(imp) => ItemKind::Impl(self.rewrite_impl(imp)?),
            ItemKind::Const(c) => ItemKind::Const(ConstDecl {
                is_comptime: c.is_comptime,
                name: c.name,
                ty: self.rewrite_type(c.ty)?,
                value: self.rewrite_expr(c.value)?,
                span: c.span,
            }),
            ItemKind::TypeAlias(ta) => ItemKind::TypeAlias(TypeAliasDecl {
                is_comptime: ta.is_comptime,
                name: ta.name,
                generics: ta.generics,
                ty: match ta.ty {
                    Some(t) => Some(self.rewrite_type(t)?),
                    None => None,
                },
                span: ta.span,
            }),
            ItemKind::ComptimeBlock(b) => ItemKind::ComptimeBlock(self.rewrite_block(b)?),
            ItemKind::Interface(iface) => ItemKind::Interface(iface),
        };
        Ok(item)
    }

    fn rewrite_struct(&mut self, mut s: StructDecl) -> Result<StructDecl, ComptimeError> {
        for field in &mut s.fields {
            field.ty = self.rewrite_type(field.ty.clone())?;
        }
        Ok(s)
    }

    fn rewrite_enum(&mut self, mut e: EnumDecl) -> Result<EnumDecl, ComptimeError> {
        for v in &mut e.variants {
            v.payload = match v.payload.clone() {
                VariantPayload::Unit => VariantPayload::Unit,
                VariantPayload::Tuple(tys) => {
                    let mut out = Vec::with_capacity(tys.len());
                    for t in tys {
                        out.push(self.rewrite_type(t)?);
                    }
                    VariantPayload::Tuple(out)
                }
                VariantPayload::Struct(fields) => {
                    let mut out = Vec::with_capacity(fields.len());
                    for mut f in fields {
                        f.ty = self.rewrite_type(f.ty)?;
                        out.push(f);
                    }
                    VariantPayload::Struct(out)
                }
            };
        }
        Ok(e)
    }

    fn rewrite_impl(&mut self, mut imp: ImplDecl) -> Result<ImplDecl, ComptimeError> {
        imp.target = self.rewrite_type(imp.target)?;
        if let Some(iface) = imp.interface {
            imp.interface = Some(self.rewrite_type(iface)?);
        }
        let mut out_items = Vec::with_capacity(imp.items.len());
        for it in imp.items {
            out_items.push(self.rewrite_item(it)?);
        }
        imp.items = out_items;
        Ok(imp)
    }

    fn rewrite_fn(&mut self, mut f: FnDecl) -> Result<FnDecl, ComptimeError> {
        for p in &mut f.params {
            p.ty = self.rewrite_type(p.ty.clone())?;
        }
        if let Some(rt) = f.ret_type {
            f.ret_type = Some(self.rewrite_type(rt)?);
        }
        if let Some(et) = f.error_type {
            f.error_type = Some(self.rewrite_type(et)?);
        }
        if let Some(body) = f.body {
            f.body = Some(self.rewrite_block(body)?);
        }
        Ok(f)
    }

    fn rewrite_type(&mut self, mut ty: TypeExpr) -> Result<TypeExpr, ComptimeError> {
        let span = ty.span;
        ty.kind = match ty.kind {
            TypeKind::Path(mut path) => {
                if !path.args.is_empty() {
                    let mut new_args = Vec::with_capacity(path.args.len());
                    for arg in path.args {
                        new_args.push(self.rewrite_type_arg(arg)?);
                    }
                    path.args = new_args;

                    let base = path
                        .segments
                        .last()
                        .map(|s| s.name.clone())
                        .unwrap_or_default();
                    if self.generic_structs.contains_key(&base) {
                        let mangled = self.enqueue_struct(&base, path.args, span)?;
                        if let Some(last) = path.segments.last_mut() {
                            last.name = mangled;
                        }
                        path.args = Vec::new();
                    } else if self.generic_enums.contains_key(&base) {
                        let mangled = self.enqueue_enum(&base, path.args, span)?;
                        if let Some(last) = path.segments.last_mut() {
                            last.name = mangled;
                        }
                        path.args = Vec::new();
                    }
                }
                TypeKind::Path(path)
            }
            TypeKind::Array { elem, len } => TypeKind::Array {
                elem: Box::new(self.rewrite_type(*elem)?),
                len: Box::new(self.rewrite_expr(*len)?),
            },
            TypeKind::Slice { elem } => TypeKind::Slice {
                elem: Box::new(self.rewrite_type(*elem)?),
            },
            TypeKind::Tuple(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                for e in elems {
                    out.push(self.rewrite_type(e)?);
                }
                TypeKind::Tuple(out)
            }
            TypeKind::RawPtr { is_mut, target } => TypeKind::RawPtr {
                is_mut,
                target: Box::new(self.rewrite_type(*target)?),
            },
            TypeKind::Fn {
                mut params,
                ret_type,
                error_type,
                using_clause,
            } => {
                for p in &mut params {
                    p.ty = self.rewrite_type(p.ty.clone())?;
                }
                let ret_type = match ret_type {
                    Some(rt) => Some(Box::new(self.rewrite_type(*rt)?)),
                    None => None,
                };
                let error_type = match error_type {
                    Some(et) => Some(Box::new(self.rewrite_type(*et)?)),
                    None => None,
                };
                TypeKind::Fn {
                    params,
                    ret_type,
                    error_type,
                    using_clause,
                }
            }
            TypeKind::Unit => TypeKind::Unit,
            TypeKind::Error => TypeKind::Error,
        };
        Ok(ty)
    }

    fn rewrite_type_arg(&mut self, arg: TypeArg) -> Result<TypeArg, ComptimeError> {
        Ok(match arg {
            TypeArg::Type(t) => TypeArg::Type(self.rewrite_type(t)?),
            TypeArg::ConstExpr(e) => TypeArg::ConstExpr(self.rewrite_expr(e)?),
        })
    }

    fn rewrite_block(&mut self, mut blk: Block) -> Result<Block, ComptimeError> {
        let mut out_stmts = Vec::with_capacity(blk.stmts.len());
        for stmt in blk.stmts {
            out_stmts.push(self.rewrite_stmt(stmt)?);
        }
        blk.stmts = out_stmts;
        if let Some(tail) = blk.tail {
            blk.tail = Some(Box::new(self.rewrite_expr(*tail)?));
        }
        Ok(blk)
    }

    fn rewrite_stmt(&mut self, mut stmt: Stmt) -> Result<Stmt, ComptimeError> {
        stmt.kind = match stmt.kind {
            StmtKind::Let { pattern, ty, value } => StmtKind::Let {
                pattern,
                ty: match ty {
                    Some(t) => Some(self.rewrite_type(t)?),
                    None => None,
                },
                value: self.rewrite_expr(value)?,
            },
            StmtKind::Var { name, ty, value } => StmtKind::Var {
                name,
                ty: match ty {
                    Some(t) => Some(self.rewrite_type(t)?),
                    None => None,
                },
                value: self.rewrite_expr(value)?,
            },
            StmtKind::Defer { body } => StmtKind::Defer {
                body: self.rewrite_expr(body)?,
            },
            StmtKind::Item(it) => StmtKind::Item(Box::new(self.rewrite_item(*it)?)),
            StmtKind::Expr { expr, has_semi } => StmtKind::Expr {
                expr: self.rewrite_expr(expr)?,
                has_semi,
            },
            StmtKind::Empty => StmtKind::Empty,
        };
        Ok(stmt)
    }

    fn rewrite_expr(&mut self, mut expr: Expr) -> Result<Expr, ComptimeError> {
        let span = expr.span;
        expr.kind = match expr.kind {
            ExprKind::Literal(lit) => ExprKind::Literal(lit),
            ExprKind::Path {
                mut segments,
                type_args,
            } => {
                if !type_args.is_empty() {
                    let mut new_args = Vec::with_capacity(type_args.len());
                    for arg in type_args {
                        new_args.push(self.rewrite_type_arg(arg)?);
                    }
                    let base = segments.last().map(|s| s.name.clone()).unwrap_or_default();
                    if self.generic_fns.contains_key(&base) {
                        let mangled = self.enqueue_fn(&base, new_args, span)?;
                        if let Some(last) = segments.last_mut() {
                            last.name = mangled;
                        }
                        ExprKind::Path {
                            segments,
                            type_args: Vec::new(),
                        }
                    } else if self.generic_structs.contains_key(&base) {
                        let mangled = self.enqueue_struct(&base, new_args, span)?;
                        if let Some(last) = segments.last_mut() {
                            last.name = mangled;
                        }
                        ExprKind::Path {
                            segments,
                            type_args: Vec::new(),
                        }
                    } else if self.generic_enums.contains_key(&base) {
                        let mangled = self.enqueue_enum(&base, new_args, span)?;
                        if let Some(last) = segments.last_mut() {
                            last.name = mangled;
                        }
                        ExprKind::Path {
                            segments,
                            type_args: Vec::new(),
                        }
                    } else {
                        ExprKind::Path {
                            segments,
                            type_args: new_args,
                        }
                    }
                } else {
                    ExprKind::Path {
                        segments,
                        type_args,
                    }
                }
            }
            ExprKind::StructLit {
                mut path,
                type_args,
                fields,
            } => {
                let mut new_fields = Vec::with_capacity(fields.len());
                for f in fields {
                    new_fields.push(FieldInit {
                        name: f.name,
                        value: match f.value {
                            Some(v) => Some(self.rewrite_expr(v)?),
                            None => None,
                        },
                        span: f.span,
                    });
                }
                if !type_args.is_empty() {
                    let mut new_args = Vec::with_capacity(type_args.len());
                    for arg in type_args {
                        new_args.push(self.rewrite_type_arg(arg)?);
                    }
                    let base = path.last().map(|s| s.name.clone()).unwrap_or_default();
                    if self.generic_structs.contains_key(&base) {
                        let mangled = self.enqueue_struct(&base, new_args, span)?;
                        if let Some(last) = path.last_mut() {
                            last.name = mangled;
                        }
                        ExprKind::StructLit {
                            path,
                            type_args: Vec::new(),
                            fields: new_fields,
                        }
                    } else {
                        ExprKind::StructLit {
                            path,
                            type_args: new_args,
                            fields: new_fields,
                        }
                    }
                } else {
                    ExprKind::StructLit {
                        path,
                        type_args,
                        fields: new_fields,
                    }
                }
            }
            ExprKind::Unary { op, expr: inner } => ExprKind::Unary {
                op,
                expr: Box::new(self.rewrite_expr(*inner)?),
            },
            ExprKind::Binary { op, lhs, rhs } => ExprKind::Binary {
                op,
                lhs: Box::new(self.rewrite_expr(*lhs)?),
                rhs: Box::new(self.rewrite_expr(*rhs)?),
            },
            ExprKind::Assign { op, target, value } => ExprKind::Assign {
                op,
                target: Box::new(self.rewrite_expr(*target)?),
                value: Box::new(self.rewrite_expr(*value)?),
            },
            ExprKind::Cast { expr: inner, ty } => ExprKind::Cast {
                expr: Box::new(self.rewrite_expr(*inner)?),
                ty: self.rewrite_type(ty)?,
            },
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => ExprKind::Range {
                start: match start {
                    Some(s) => Some(Box::new(self.rewrite_expr(*s)?)),
                    None => None,
                },
                end: match end {
                    Some(e) => Some(Box::new(self.rewrite_expr(*e)?)),
                    None => None,
                },
                inclusive,
            },
            ExprKind::Field { receiver, field } => ExprKind::Field {
                receiver: Box::new(self.rewrite_expr(*receiver)?),
                field,
            },
            ExprKind::Index { receiver, index } => ExprKind::Index {
                receiver: Box::new(self.rewrite_expr(*receiver)?),
                index: Box::new(self.rewrite_expr(*index)?),
            },
            ExprKind::Call { callee, args } => {
                let callee = Box::new(self.rewrite_expr(*callee)?);
                let mut new_args = Vec::with_capacity(args.len());
                for arg in args {
                    new_args.push(CallArg {
                        mode: arg.mode,
                        expr: self.rewrite_expr(arg.expr)?,
                        span: arg.span,
                    });
                }
                ExprKind::Call {
                    callee,
                    args: new_args,
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => {
                let receiver = Box::new(self.rewrite_expr(*receiver)?);
                let mut new_targs = Vec::with_capacity(type_args.len());
                for ta in type_args {
                    new_targs.push(self.rewrite_type_arg(ta)?);
                }
                let mut new_args = Vec::with_capacity(args.len());
                for arg in args {
                    new_args.push(CallArg {
                        mode: arg.mode,
                        expr: self.rewrite_expr(arg.expr)?,
                        span: arg.span,
                    });
                }
                ExprKind::MethodCall {
                    receiver,
                    method,
                    type_args: new_targs,
                    args: new_args,
                }
            }
            ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } => {
                let mut new_targs = Vec::with_capacity(type_args.len());
                for ta in type_args {
                    new_targs.push(self.rewrite_type_arg(ta)?);
                }
                let mut new_args = Vec::with_capacity(args.len());
                for arg in args {
                    new_args.push(CallArg {
                        mode: arg.mode,
                        expr: self.rewrite_expr(arg.expr)?,
                        span: arg.span,
                    });
                }
                ExprKind::BuiltinCall {
                    name,
                    type_args: new_targs,
                    args: new_args,
                }
            }
            ExprKind::ArrayLit(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                for e in elems {
                    out.push(self.rewrite_expr(e)?);
                }
                ExprKind::ArrayLit(out)
            }
            ExprKind::ArrayRepeat { value, count } => ExprKind::ArrayRepeat {
                value: Box::new(self.rewrite_expr(*value)?),
                count: Box::new(self.rewrite_expr(*count)?),
            },
            ExprKind::TupleLit(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                for e in elems {
                    out.push(self.rewrite_expr(e)?);
                }
                ExprKind::TupleLit(out)
            }
            ExprKind::Block(b) => ExprKind::Block(self.rewrite_block(b)?),
            ExprKind::If {
                is_comptime,
                cond,
                then_branch,
                else_branch,
            } => ExprKind::If {
                is_comptime,
                cond: Box::new(self.rewrite_expr(*cond)?),
                then_branch: self.rewrite_block(then_branch)?,
                else_branch: match else_branch {
                    Some(eb) => Some(Box::new(self.rewrite_expr(*eb)?)),
                    None => None,
                },
            },
            ExprKind::While { cond, body } => ExprKind::While {
                cond: Box::new(self.rewrite_expr(*cond)?),
                body: self.rewrite_block(body)?,
            },
            ExprKind::For {
                is_comptime,
                binding,
                iter,
                body,
            } => ExprKind::For {
                is_comptime,
                binding,
                iter: Box::new(self.rewrite_expr(*iter)?),
                body: self.rewrite_block(body)?,
            },
            ExprKind::Loop { max_iters, body } => ExprKind::Loop {
                max_iters: match max_iters {
                    Some(m) => Some(Box::new(self.rewrite_expr(*m)?)),
                    None => None,
                },
                body: self.rewrite_block(body)?,
            },
            ExprKind::Match { scrutinee, arms } => {
                let scrutinee = Box::new(self.rewrite_expr(*scrutinee)?);
                let mut new_arms = Vec::with_capacity(arms.len());
                for arm in arms {
                    new_arms.push(MatchArm {
                        pattern: arm.pattern,
                        guard: match arm.guard {
                            Some(g) => Some(self.rewrite_expr(g)?),
                            None => None,
                        },
                        body: self.rewrite_expr(arm.body)?,
                        span: arm.span,
                    });
                }
                ExprKind::Match {
                    scrutinee,
                    arms: new_arms,
                }
            }
            ExprKind::With { bindings, body } => {
                let mut new_bindings = Vec::with_capacity(bindings.len());
                for b in bindings {
                    new_bindings.push(WithBinding {
                        is_inout: b.is_inout,
                        name: b.name,
                        value: self.rewrite_expr(b.value)?,
                        span: b.span,
                    });
                }
                ExprKind::With {
                    bindings: new_bindings,
                    body: self.rewrite_block(body)?,
                }
            }
            ExprKind::Comptime { body } => ExprKind::Comptime {
                body: self.rewrite_block(body)?,
            },
            ExprKind::Raw { caps, body } => ExprKind::Raw {
                caps,
                body: self.rewrite_block(body)?,
            },
            ExprKind::Try { expr: inner } => ExprKind::Try {
                expr: Box::new(self.rewrite_expr(*inner)?),
            },
            ExprKind::Catch {
                expr: inner,
                err_binding,
                handler,
            } => ExprKind::Catch {
                expr: Box::new(self.rewrite_expr(*inner)?),
                err_binding,
                handler: Box::new(self.rewrite_expr(*handler)?),
            },
            ExprKind::Return { value } => ExprKind::Return {
                value: match value {
                    Some(v) => Some(Box::new(self.rewrite_expr(*v)?)),
                    None => None,
                },
            },
            ExprKind::Yield { is_inout, value } => ExprKind::Yield {
                is_inout,
                value: Box::new(self.rewrite_expr(*value)?),
            },
            ExprKind::Fail { error } => ExprKind::Fail {
                error: Box::new(self.rewrite_expr(*error)?),
            },
            ExprKind::Break { value } => ExprKind::Break {
                value: match value {
                    Some(v) => Some(Box::new(self.rewrite_expr(*v)?)),
                    None => None,
                },
            },
            ExprKind::Continue => ExprKind::Continue,
            ExprKind::Error => ExprKind::Error,
        };
        Ok(expr)
    }
}

fn build_subst_map(params: &[GenericParam], args: &[TypeArg]) -> HashMap<String, TypeArg> {
    params
        .iter()
        .zip(args.iter())
        .map(|(p, a)| (p.name.name.clone(), a.clone()))
        .collect()
}

fn substitute_struct(mut s: StructDecl, subst: &HashMap<String, TypeArg>) -> StructDecl {
    s.fields = s
        .fields
        .into_iter()
        .map(|mut f| {
            f.ty = substitute_type(f.ty, subst);
            f
        })
        .collect();
    s.where_clause = s
        .where_clause
        .into_iter()
        .map(|w| substitute_where(w, subst))
        .collect();
    s
}

fn substitute_enum(mut e: EnumDecl, subst: &HashMap<String, TypeArg>) -> EnumDecl {
    e.variants = e
        .variants
        .into_iter()
        .map(|mut v| {
            v.payload = match v.payload {
                VariantPayload::Unit => VariantPayload::Unit,
                VariantPayload::Tuple(tys) => VariantPayload::Tuple(
                    tys.into_iter().map(|t| substitute_type(t, subst)).collect(),
                ),
                VariantPayload::Struct(fields) => VariantPayload::Struct(
                    fields
                        .into_iter()
                        .map(|mut f: FieldDecl| {
                            f.ty = substitute_type(f.ty, subst);
                            f
                        })
                        .collect(),
                ),
            };
            v
        })
        .collect();
    e.where_clause = e
        .where_clause
        .into_iter()
        .map(|w| substitute_where(w, subst))
        .collect();
    e
}

fn substitute_fn(mut f: FnDecl, subst: &HashMap<String, TypeArg>) -> FnDecl {
    f.params = f
        .params
        .into_iter()
        .map(|mut p: Param| {
            p.ty = substitute_type(p.ty, subst);
            p
        })
        .collect();
    f.ret_type = f.ret_type.map(|t| substitute_type(t, subst));
    f.error_type = f.error_type.map(|t| substitute_type(t, subst));
    f.where_clause = f
        .where_clause
        .into_iter()
        .map(|w| substitute_where(w, subst))
        .collect();
    f.body = f.body.map(|b| substitute_block(b, subst));
    f
}

fn substitute_where(w: WherePredicate, subst: &HashMap<String, TypeArg>) -> WherePredicate {
    match w {
        WherePredicate::TypeBound {
            target,
            bounds,
            span,
        } => WherePredicate::TypeBound {
            target: substitute_type_path(target, subst),
            bounds: bounds
                .into_iter()
                .map(|b| substitute_type_path(b, subst))
                .collect(),
            span,
        },
        WherePredicate::Requires { expr, span } => WherePredicate::Requires {
            expr: substitute_expr(expr, subst),
            span,
        },
        WherePredicate::StaticRequires { expr, span } => WherePredicate::StaticRequires {
            expr: substitute_expr(expr, subst),
            span,
        },
        WherePredicate::Ensures { expr, span } => WherePredicate::Ensures {
            expr: substitute_expr(expr, subst),
            span,
        },
        WherePredicate::StaticEnsures { expr, span } => WherePredicate::StaticEnsures {
            expr: substitute_expr(expr, subst),
            span,
        },
        WherePredicate::Invariant { expr, span } => WherePredicate::Invariant {
            expr: substitute_expr(expr, subst),
            span,
        },
    }
}

fn substitute_type_path(mut p: TypePath, subst: &HashMap<String, TypeArg>) -> TypePath {
    p.args = p
        .args
        .into_iter()
        .map(|a| substitute_type_arg(a, subst))
        .collect();
    p
}

fn substitute_type_arg(arg: TypeArg, subst: &HashMap<String, TypeArg>) -> TypeArg {
    match arg {
        TypeArg::Type(t) => TypeArg::Type(substitute_type(t, subst)),
        TypeArg::ConstExpr(e) => TypeArg::ConstExpr(substitute_expr(e, subst)),
    }
}

fn substitute_type(mut ty: TypeExpr, subst: &HashMap<String, TypeArg>) -> TypeExpr {
    match ty.kind {
        TypeKind::Path(path) => {
            if path.segments.len() == 1 && path.args.is_empty() {
                let name = &path.segments[0].name;
                if let Some(TypeArg::Type(replacement)) = subst.get(name) {
                    return replacement.clone();
                }
            }
            ty.kind = TypeKind::Path(substitute_type_path(path, subst));
            ty
        }
        TypeKind::Array { elem, len } => TypeExpr::new(
            TypeKind::Array {
                elem: Box::new(substitute_type(*elem, subst)),
                len: Box::new(substitute_expr(*len, subst)),
            },
            ty.span,
        ),
        TypeKind::Slice { elem } => TypeExpr::new(
            TypeKind::Slice {
                elem: Box::new(substitute_type(*elem, subst)),
            },
            ty.span,
        ),
        TypeKind::Tuple(elems) => TypeExpr::new(
            TypeKind::Tuple(
                elems
                    .into_iter()
                    .map(|e| substitute_type(e, subst))
                    .collect(),
            ),
            ty.span,
        ),
        TypeKind::RawPtr { is_mut, target } => TypeExpr::new(
            TypeKind::RawPtr {
                is_mut,
                target: Box::new(substitute_type(*target, subst)),
            },
            ty.span,
        ),
        TypeKind::Fn {
            mut params,
            ret_type,
            error_type,
            using_clause,
        } => {
            for p in &mut params {
                p.ty = substitute_type(p.ty.clone(), subst);
            }
            TypeExpr::new(
                TypeKind::Fn {
                    params,
                    ret_type: ret_type.map(|t| Box::new(substitute_type(*t, subst))),
                    error_type: error_type.map(|t| Box::new(substitute_type(*t, subst))),
                    using_clause,
                },
                ty.span,
            )
        }
        TypeKind::Unit | TypeKind::Error => ty,
    }
}

fn substitute_block(mut blk: Block, subst: &HashMap<String, TypeArg>) -> Block {
    blk.stmts = blk
        .stmts
        .into_iter()
        .map(|s| substitute_stmt(s, subst))
        .collect();
    blk.tail = blk.tail.map(|e| Box::new(substitute_expr(*e, subst)));
    blk
}

fn substitute_stmt(mut stmt: Stmt, subst: &HashMap<String, TypeArg>) -> Stmt {
    stmt.kind = match stmt.kind {
        StmtKind::Let { pattern, ty, value } => StmtKind::Let {
            pattern: substitute_pattern(pattern, subst),
            ty: ty.map(|t| substitute_type(t, subst)),
            value: substitute_expr(value, subst),
        },
        StmtKind::Var { name, ty, value } => StmtKind::Var {
            name,
            ty: ty.map(|t| substitute_type(t, subst)),
            value: substitute_expr(value, subst),
        },
        StmtKind::Defer { body } => StmtKind::Defer {
            body: substitute_expr(body, subst),
        },
        StmtKind::Item(it) => StmtKind::Item(it),
        StmtKind::Expr { expr, has_semi } => StmtKind::Expr {
            expr: substitute_expr(expr, subst),
            has_semi,
        },
        StmtKind::Empty => StmtKind::Empty,
    };
    stmt
}

fn substitute_pattern(mut pat: Pattern, _subst: &HashMap<String, TypeArg>) -> Pattern {
    pat.kind = match pat.kind {
        PatternKind::Tuple(ps) => PatternKind::Tuple(
            ps.into_iter()
                .map(|p| substitute_pattern(p, _subst))
                .collect(),
        ),
        PatternKind::Variant { path, args } => PatternKind::Variant {
            path,
            args: args
                .into_iter()
                .map(|p| substitute_pattern(p, _subst))
                .collect(),
        },
        PatternKind::Struct {
            path,
            fields,
            has_rest,
        } => PatternKind::Struct {
            path,
            fields: fields
                .into_iter()
                .map(|f: PatField| PatField {
                    name: f.name,
                    pattern: f.pattern.map(|p| substitute_pattern(p, _subst)),
                    span: f.span,
                })
                .collect(),
            has_rest,
        },
        PatternKind::Or(ps) => PatternKind::Or(
            ps.into_iter()
                .map(|p| substitute_pattern(p, _subst))
                .collect(),
        ),
        other => other,
    };
    pat
}

fn substitute_expr(mut expr: Expr, subst: &HashMap<String, TypeArg>) -> Expr {
    expr.kind = match expr.kind {
        ExprKind::Path {
            segments,
            type_args,
        } => {
            if segments.len() == 1
                && type_args.is_empty()
                && let Some(TypeArg::ConstExpr(replacement)) = subst.get(&segments[0].name)
            {
                return replacement.clone();
            }
            ExprKind::Path {
                segments,
                type_args: type_args
                    .into_iter()
                    .map(|a| substitute_type_arg(a, subst))
                    .collect(),
            }
        }
        ExprKind::StructLit {
            path,
            type_args,
            fields,
        } => ExprKind::StructLit {
            path,
            type_args: type_args
                .into_iter()
                .map(|a| substitute_type_arg(a, subst))
                .collect(),
            fields: fields
                .into_iter()
                .map(|f| FieldInit {
                    name: f.name,
                    value: f.value.map(|v| substitute_expr(v, subst)),
                    span: f.span,
                })
                .collect(),
        },
        ExprKind::Unary { op, expr: inner } => ExprKind::Unary {
            op,
            expr: Box::new(substitute_expr(*inner, subst)),
        },
        ExprKind::Binary { op, lhs, rhs } => ExprKind::Binary {
            op,
            lhs: Box::new(substitute_expr(*lhs, subst)),
            rhs: Box::new(substitute_expr(*rhs, subst)),
        },
        ExprKind::Assign { op, target, value } => ExprKind::Assign {
            op,
            target: Box::new(substitute_expr(*target, subst)),
            value: Box::new(substitute_expr(*value, subst)),
        },
        ExprKind::Cast { expr: inner, ty } => ExprKind::Cast {
            expr: Box::new(substitute_expr(*inner, subst)),
            ty: substitute_type(ty, subst),
        },
        ExprKind::Range {
            start,
            end,
            inclusive,
        } => ExprKind::Range {
            start: start.map(|s| Box::new(substitute_expr(*s, subst))),
            end: end.map(|e| Box::new(substitute_expr(*e, subst))),
            inclusive,
        },
        ExprKind::Field { receiver, field } => ExprKind::Field {
            receiver: Box::new(substitute_expr(*receiver, subst)),
            field,
        },
        ExprKind::Index { receiver, index } => ExprKind::Index {
            receiver: Box::new(substitute_expr(*receiver, subst)),
            index: Box::new(substitute_expr(*index, subst)),
        },
        ExprKind::Call { callee, args } => ExprKind::Call {
            callee: Box::new(substitute_expr(*callee, subst)),
            args: args
                .into_iter()
                .map(|a| CallArg {
                    mode: a.mode,
                    expr: substitute_expr(a.expr, subst),
                    span: a.span,
                })
                .collect(),
        },
        ExprKind::MethodCall {
            receiver,
            method,
            type_args,
            args,
        } => ExprKind::MethodCall {
            receiver: Box::new(substitute_expr(*receiver, subst)),
            method,
            type_args: type_args
                .into_iter()
                .map(|a| substitute_type_arg(a, subst))
                .collect(),
            args: args
                .into_iter()
                .map(|a| CallArg {
                    mode: a.mode,
                    expr: substitute_expr(a.expr, subst),
                    span: a.span,
                })
                .collect(),
        },
        ExprKind::BuiltinCall {
            name,
            type_args,
            args,
        } => ExprKind::BuiltinCall {
            name,
            type_args: type_args
                .into_iter()
                .map(|a| substitute_type_arg(a, subst))
                .collect(),
            args: args
                .into_iter()
                .map(|a| CallArg {
                    mode: a.mode,
                    expr: substitute_expr(a.expr, subst),
                    span: a.span,
                })
                .collect(),
        },
        ExprKind::ArrayLit(elems) => ExprKind::ArrayLit(
            elems
                .into_iter()
                .map(|e| substitute_expr(e, subst))
                .collect(),
        ),
        ExprKind::ArrayRepeat { value, count } => ExprKind::ArrayRepeat {
            value: Box::new(substitute_expr(*value, subst)),
            count: Box::new(substitute_expr(*count, subst)),
        },
        ExprKind::TupleLit(elems) => ExprKind::TupleLit(
            elems
                .into_iter()
                .map(|e| substitute_expr(e, subst))
                .collect(),
        ),
        ExprKind::Block(b) => ExprKind::Block(substitute_block(b, subst)),
        ExprKind::If {
            is_comptime,
            cond,
            then_branch,
            else_branch,
        } => ExprKind::If {
            is_comptime,
            cond: Box::new(substitute_expr(*cond, subst)),
            then_branch: substitute_block(then_branch, subst),
            else_branch: else_branch.map(|eb| Box::new(substitute_expr(*eb, subst))),
        },
        ExprKind::While { cond, body } => ExprKind::While {
            cond: Box::new(substitute_expr(*cond, subst)),
            body: substitute_block(body, subst),
        },
        ExprKind::For {
            is_comptime,
            binding,
            iter,
            body,
        } => ExprKind::For {
            is_comptime,
            binding: substitute_pattern(binding, subst),
            iter: Box::new(substitute_expr(*iter, subst)),
            body: substitute_block(body, subst),
        },
        ExprKind::Loop { max_iters, body } => ExprKind::Loop {
            max_iters: max_iters.map(|m| Box::new(substitute_expr(*m, subst))),
            body: substitute_block(body, subst),
        },
        ExprKind::Match { scrutinee, arms } => ExprKind::Match {
            scrutinee: Box::new(substitute_expr(*scrutinee, subst)),
            arms: arms
                .into_iter()
                .map(|arm| MatchArm {
                    pattern: substitute_pattern(arm.pattern, subst),
                    guard: arm.guard.map(|g| substitute_expr(g, subst)),
                    body: substitute_expr(arm.body, subst),
                    span: arm.span,
                })
                .collect(),
        },
        ExprKind::With { bindings, body } => ExprKind::With {
            bindings: bindings
                .into_iter()
                .map(|b| WithBinding {
                    is_inout: b.is_inout,
                    name: b.name,
                    value: substitute_expr(b.value, subst),
                    span: b.span,
                })
                .collect(),
            body: substitute_block(body, subst),
        },
        ExprKind::Comptime { body } => ExprKind::Comptime {
            body: substitute_block(body, subst),
        },
        ExprKind::Raw { caps, body } => ExprKind::Raw {
            caps,
            body: substitute_block(body, subst),
        },
        ExprKind::Try { expr: inner } => ExprKind::Try {
            expr: Box::new(substitute_expr(*inner, subst)),
        },
        ExprKind::Catch {
            expr: inner,
            err_binding,
            handler,
        } => ExprKind::Catch {
            expr: Box::new(substitute_expr(*inner, subst)),
            err_binding,
            handler: Box::new(substitute_expr(*handler, subst)),
        },
        ExprKind::Return { value } => ExprKind::Return {
            value: value.map(|v| Box::new(substitute_expr(*v, subst))),
        },
        ExprKind::Yield { is_inout, value } => ExprKind::Yield {
            is_inout,
            value: Box::new(substitute_expr(*value, subst)),
        },
        ExprKind::Fail { error } => ExprKind::Fail {
            error: Box::new(substitute_expr(*error, subst)),
        },
        ExprKind::Break { value } => ExprKind::Break {
            value: value.map(|v| Box::new(substitute_expr(*v, subst))),
        },
        other => other,
    };
    expr
}

// Keep unused imports clean if Ident/VariantDecl are referenced only via AST fields.
#[allow(dead_code)]
fn _touch_ast_types(_: Option<Ident>, _: Option<VariantDecl>) {}
