//! Deterministic Fermix AST-to-source renderer for inspecting and round-trip parsing
//! compile-time generated structs, impl blocks, and type expressions.

use fermix_syntax::ast::{
    AssignOp, Attribute, BinaryOp, Block, CallArg, Expr, ExprKind, FieldDecl, FnDecl, GenericParam,
    ImplDecl, Item, ItemKind, LayoutModifier, Literal, Param, ParamMode, Pattern, PatternKind,
    Stmt, StmtKind, StructDecl, TypeArg, TypeExpr, TypeKind, TypePath, UnaryOp, Visibility,
};
use std::fmt::Write as _;

/// Renders a [`StructDecl`] as valid Fermix v0.1 source code.
pub fn render_struct_decl(decl: &StructDecl) -> String {
    let mut out = String::new();
    write_struct_decl(&mut out, decl, 0);
    out
}

/// Renders an [`ImplDecl`] as valid Fermix v0.1 source code.
pub fn render_impl_decl(decl: &ImplDecl) -> String {
    let mut out = String::new();
    write_impl_decl(&mut out, decl, 0);
    out
}

/// Renders a top-level [`Item`] as valid Fermix v0.1 source code.
pub fn render_item(item: &Item) -> String {
    let mut out = String::new();
    write_item(&mut out, item, 0);
    out
}

/// Renders a [`TypeExpr`] as valid Fermix v0.1 syntax.
pub fn render_type_expr(ty: &TypeExpr) -> String {
    let mut out = String::new();
    write_type_expr(&mut out, ty);
    out
}

/// Renders an [`Expr`] as valid Fermix v0.1 syntax.
pub fn render_expr(expr: &Expr) -> String {
    let mut out = String::new();
    write_expr(&mut out, expr, 0);
    out
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("    ");
    }
}

fn write_item(out: &mut String, item: &Item, indent: usize) {
    for attr in &item.attrs {
        push_indent(out, indent);
        write_attr(out, attr);
        out.push('\n');
    }
    push_indent(out, indent);
    write_visibility(out, &item.vis);
    match &item.kind {
        ItemKind::Struct(s) => write_struct_decl_inline(out, s, indent),
        ItemKind::Impl(imp) => write_impl_decl_inline(out, imp, indent),
        ItemKind::Fn(f) => write_fn_decl_inline(out, f, indent),
        ItemKind::Subscript(s) => {
            let _ = write!(out, "subscript {}", s.name.name);
            write_generics(out, &s.generics);
            out.push('(');
            for (i, p) in s.params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                match p.mode {
                    fermix_syntax::ast::ParamMode::Let => {}
                    fermix_syntax::ast::ParamMode::Inout => out.push_str("inout "),
                    fermix_syntax::ast::ParamMode::Sink => out.push_str("sink "),
                    fermix_syntax::ast::ParamMode::Comptime => out.push_str("comptime "),
                }
                let _ = write!(out, "{}: ", p.name.name);
                write_type_expr(out, &p.ty);
            }
            out.push_str(") -> ");
            if s.yield_mode == fermix_syntax::ast::ParamMode::Inout {
                out.push_str("inout ");
            }
            write_type_expr(out, &s.yield_type);
            if let Some(body) = &s.body {
                out.push(' ');
                write_block(out, body, indent);
                out.push('\n');
            } else {
                out.push_str(";\n");
            }
        }
        ItemKind::Const(c) => {
            if c.is_comptime {
                out.push_str("comptime ");
            }
            let _ = write!(out, "const {}: ", c.name.name);
            write_type_expr(out, &c.ty);
            out.push_str(" = ");
            write_expr(out, &c.value, indent);
            out.push_str(";\n");
        }
        ItemKind::TypeAlias(ta) => {
            if ta.is_comptime {
                out.push_str("comptime ");
            }
            let _ = write!(out, "type {}", ta.name.name);
            write_generics(out, &ta.generics);
            if let Some(ty) = &ta.ty {
                out.push_str(" = ");
                write_type_expr(out, ty);
            }
            out.push_str(";\n");
        }
        ItemKind::ComptimeBlock(block) => {
            out.push_str("comptime ");
            write_block(out, block, indent);
            out.push('\n');
        }
        ItemKind::Enum(e) => {
            write_layout(out, e.layout);
            let _ = writeln!(out, "enum {} {{ /* ... */ }}", e.name.name);
        }
        ItemKind::Interface(i) => {
            let _ = writeln!(out, "interface {} {{ /* ... */ }}", i.name.name);
        }
    }
}

fn write_visibility(out: &mut String, vis: &Visibility) {
    match vis {
        Visibility::Private => {}
        Visibility::Pub(_) => out.push_str("pub "),
        Visibility::Export { abi, .. } => {
            out.push_str("export ");
            if let Some(abi) = abi {
                let _ = write!(out, "abi({:?}) ", abi.value);
            }
        }
    }
}

fn write_layout(out: &mut String, layout: LayoutModifier) {
    match layout {
        LayoutModifier::Default => {}
        LayoutModifier::Frozen => out.push_str("frozen "),
        LayoutModifier::Resilient => out.push_str("resilient "),
    }
}

fn write_attr(out: &mut String, attr: &Attribute) {
    let _ = write!(out, "@{}", attr.name.name);
    if !attr.args.is_empty() {
        out.push('(');
        for (i, arg) in attr.args.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_expr(out, arg, 0);
        }
        out.push(')');
    }
}

fn write_struct_decl(out: &mut String, decl: &StructDecl, indent: usize) {
    push_indent(out, indent);
    write_struct_decl_inline(out, decl, indent);
}

fn write_struct_decl_inline(out: &mut String, decl: &StructDecl, indent: usize) {
    write_layout(out, decl.layout);
    let _ = write!(out, "struct {}", decl.name.name);
    write_generics(out, &decl.generics);
    out.push_str(" {\n");
    for field in &decl.fields {
        write_field_decl(out, field, indent + 1);
    }
    push_indent(out, indent);
    out.push_str("}\n");
}

fn write_field_decl(out: &mut String, field: &FieldDecl, indent: usize) {
    for attr in &field.attrs {
        push_indent(out, indent);
        write_attr(out, attr);
        out.push('\n');
    }
    push_indent(out, indent);
    if field.is_pub {
        out.push_str("pub ");
    }
    let _ = write!(out, "{}: ", field.name.name);
    write_type_expr(out, &field.ty);
    out.push_str(",\n");
}

fn write_impl_decl(out: &mut String, decl: &ImplDecl, indent: usize) {
    push_indent(out, indent);
    write_impl_decl_inline(out, decl, indent);
}

fn write_impl_decl_inline(out: &mut String, decl: &ImplDecl, indent: usize) {
    out.push_str("impl");
    write_generics(out, &decl.generics);
    out.push(' ');
    if let Some(iface) = &decl.interface {
        write_type_expr(out, iface);
        out.push_str(" for ");
    }
    write_type_expr(out, &decl.target);
    out.push_str(" {\n");
    for item in &decl.items {
        write_item(out, item, indent + 1);
    }
    push_indent(out, indent);
    out.push_str("}\n");
}

fn write_fn_decl_inline(out: &mut String, decl: &FnDecl, indent: usize) {
    if decl.is_comptime {
        out.push_str("comptime ");
    }
    let _ = write!(out, "fn {}", decl.name.name);
    write_generics(out, &decl.generics);
    out.push('(');
    for (i, param) in decl.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_param(out, param);
    }
    out.push(')');
    if let Some(ret) = &decl.ret_type {
        out.push_str(" -> ");
        write_type_expr(out, ret);
    }
    if let Some(err) = &decl.error_type {
        out.push_str(" ! ");
        write_type_expr(out, err);
    }
    if let Some(body) = &decl.body {
        out.push(' ');
        write_block(out, body, indent);
        out.push('\n');
    } else {
        out.push_str(";\n");
    }
}

fn write_generics(out: &mut String, generics: &[GenericParam]) {
    if generics.is_empty() {
        return;
    }
    out.push('[');
    for (i, g) in generics.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if g.is_comptime {
            out.push_str("comptime ");
        }
        out.push_str(&g.name.name);
        if let Some(ty) = &g.ty {
            out.push_str(": ");
            write_type_expr(out, ty);
        }
    }
    out.push(']');
}

fn write_param(out: &mut String, param: &Param) {
    match param.mode {
        ParamMode::Let => {}
        ParamMode::Inout => out.push_str("inout "),
        ParamMode::Sink => out.push_str("sink "),
        ParamMode::Comptime => out.push_str("comptime "),
    }
    let _ = write!(out, "{}: ", param.name.name);
    write_type_expr(out, &param.ty);
}

fn write_type_expr(out: &mut String, ty: &TypeExpr) {
    match &ty.kind {
        TypeKind::Path(path) => write_type_path(out, path),
        TypeKind::Array { elem, len } => {
            out.push('[');
            write_type_expr(out, elem);
            out.push_str("; ");
            write_expr(out, len, 0);
            out.push(']');
        }
        TypeKind::Slice { elem } => {
            out.push('[');
            write_type_expr(out, elem);
            out.push(']');
        }
        TypeKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_type_expr(out, e);
            }
            out.push(')');
        }
        TypeKind::RawPtr { is_mut, target } => {
            out.push_str(if *is_mut { "*var " } else { "*" });
            write_type_expr(out, target);
        }
        TypeKind::Fn {
            params,
            ret_type,
            error_type,
            ..
        } => {
            out.push_str("fn(");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_type_expr(out, &p.ty);
            }
            out.push(')');
            if let Some(ret) = ret_type {
                out.push_str(" -> ");
                write_type_expr(out, ret);
            }
            if let Some(err) = error_type {
                out.push_str(" ! ");
                write_type_expr(out, err);
            }
        }
        TypeKind::Unit => out.push_str("unit"),
        TypeKind::Error => out.push_str("<error>"),
    }
}

fn write_type_path(out: &mut String, path: &TypePath) {
    for (i, seg) in path.segments.iter().enumerate() {
        if i > 0 {
            out.push('.');
        }
        out.push_str(&seg.name);
    }
    if !path.args.is_empty() {
        out.push('[');
        for (i, arg) in path.args.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            match arg {
                TypeArg::Type(t) => write_type_expr(out, t),
                TypeArg::ConstExpr(e) => write_expr(out, e, 0),
            }
        }
        out.push(']');
    }
}

fn write_block(out: &mut String, block: &Block, indent: usize) {
    out.push_str("{\n");
    for stmt in &block.stmts {
        write_stmt(out, stmt, indent + 1);
    }
    if let Some(tail) = &block.tail {
        push_indent(out, indent + 1);
        write_expr(out, tail, indent + 1);
        out.push('\n');
    }
    push_indent(out, indent);
    out.push('}');
}

fn write_stmt(out: &mut String, stmt: &Stmt, indent: usize) {
    push_indent(out, indent);
    match &stmt.kind {
        StmtKind::Let { pattern, ty, value } => {
            out.push_str("let ");
            write_pattern(out, pattern);
            if let Some(t) = ty {
                out.push_str(": ");
                write_type_expr(out, t);
            }
            out.push_str(" = ");
            write_expr(out, value, indent);
            out.push_str(";\n");
        }
        StmtKind::Var { name, ty, value } => {
            let _ = write!(out, "var {}", name.name);
            if let Some(t) = ty {
                out.push_str(": ");
                write_type_expr(out, t);
            }
            out.push_str(" = ");
            write_expr(out, value, indent);
            out.push_str(";\n");
        }
        StmtKind::Expr { expr, has_semi } => {
            write_expr(out, expr, indent);
            if *has_semi {
                out.push(';');
            }
            out.push('\n');
        }
        StmtKind::Defer { body } => {
            out.push_str("defer ");
            write_expr(out, body, indent);
            out.push_str(";\n");
        }
        StmtKind::Item(item) => {
            write_item(out, item, indent);
        }
        StmtKind::Empty => out.push_str(";\n"),
    }
}

fn write_pattern(out: &mut String, pat: &Pattern) {
    match &pat.kind {
        PatternKind::Wildcard => out.push('_'),
        PatternKind::Ident(id) => out.push_str(&id.name),
        PatternKind::Literal(lit) => write_literal(out, lit),
        _ => out.push('_'),
    }
}

fn write_literal(out: &mut String, lit: &Literal) {
    match lit {
        Literal::Int(s) | Literal::Float(s) => out.push_str(s),
        Literal::Char(c) => {
            let _ = write!(out, "{c:?}");
        }
        Literal::String(s) => {
            let _ = write!(out, "{s:?}");
        }
        Literal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
    }
}

fn write_expr(out: &mut String, expr: &Expr, indent: usize) {
    match &expr.kind {
        ExprKind::Literal(lit) => write_literal(out, lit),
        ExprKind::Path {
            segments,
            type_args,
        } => {
            for (i, seg) in segments.iter().enumerate() {
                if i > 0 {
                    out.push('.');
                }
                out.push_str(&seg.name);
            }
            write_expr_type_args(out, type_args);
        }
        ExprKind::Unary { op, expr } => {
            out.push_str(match op {
                UnaryOp::Neg => "-",
                UnaryOp::Not => "!",
                UnaryOp::BitNot => "~",
                UnaryOp::Deref => "*",
            });
            write_expr(out, expr, indent);
        }
        ExprKind::Binary { op, lhs, rhs } => {
            out.push('(');
            write_expr(out, lhs, indent);
            out.push(' ');
            out.push_str(match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Rem => "%",
                BinaryOp::BitAnd => "&",
                BinaryOp::BitOr => "|",
                BinaryOp::BitXor => "^",
                BinaryOp::Shl => "<<",
                BinaryOp::Shr => ">>",
                BinaryOp::Eq => "==",
                BinaryOp::Ne => "!=",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::Ge => ">=",
                BinaryOp::And => "&&",
                BinaryOp::Or => "||",
            });
            out.push(' ');
            write_expr(out, rhs, indent);
            out.push(')');
        }
        ExprKind::Assign { op, target, value } => {
            write_expr(out, target, indent);
            out.push(' ');
            out.push_str(match op {
                AssignOp::Assign => "=",
                AssignOp::AddAssign => "+=",
                AssignOp::SubAssign => "-=",
                AssignOp::MulAssign => "*=",
                AssignOp::DivAssign => "/=",
                AssignOp::RemAssign => "%=",
                AssignOp::BitAndAssign => "&=",
                AssignOp::BitOrAssign => "|=",
                AssignOp::BitXorAssign => "^=",
                AssignOp::ShlAssign => "<<=",
                AssignOp::ShrAssign => ">>=",
            });
            out.push(' ');
            write_expr(out, value, indent);
        }
        ExprKind::Field { receiver, field } => {
            write_expr(out, receiver, indent);
            let _ = write!(out, ".{}", field.name);
        }
        ExprKind::Index { receiver, index } => {
            write_expr(out, receiver, indent);
            out.push('[');
            write_expr(out, index, indent);
            out.push(']');
        }
        ExprKind::Call { callee, args } => {
            write_expr(out, callee, indent);
            write_call_args(out, args, indent);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            type_args,
            args,
        } => {
            write_expr(out, receiver, indent);
            let _ = write!(out, ".{}", method.name);
            write_expr_type_args(out, type_args);
            write_call_args(out, args, indent);
        }
        ExprKind::BuiltinCall {
            name,
            type_args,
            args,
        } => {
            let _ = write!(out, "@{}", name.name);
            write_expr_type_args(out, type_args);
            write_call_args(out, args, indent);
        }
        ExprKind::StructLit {
            path,
            type_args,
            fields,
        } => {
            for (i, seg) in path.iter().enumerate() {
                if i > 0 {
                    out.push('.');
                }
                out.push_str(&seg.name);
            }
            write_expr_type_args(out, type_args);
            out.push_str(".{ ");
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&f.name.name);
                if let Some(val) = &f.value {
                    out.push_str(": ");
                    write_expr(out, val, indent);
                }
            }
            out.push_str(" }");
        }
        ExprKind::Block(block) => write_block(out, block, indent),
        ExprKind::If {
            is_comptime,
            cond,
            then_branch,
            else_branch,
        } => {
            if *is_comptime {
                out.push_str("comptime ");
            }
            out.push_str("if ");
            write_expr(out, cond, indent);
            out.push(' ');
            write_block(out, then_branch, indent);
            if let Some(eb) = else_branch {
                out.push_str(" else ");
                write_expr(out, eb, indent);
            }
        }
        ExprKind::While { cond, body } => {
            out.push_str("while ");
            write_expr(out, cond, indent);
            out.push(' ');
            write_block(out, body, indent);
        }
        ExprKind::Return { value } => {
            out.push_str("return");
            if let Some(v) = value {
                out.push(' ');
                write_expr(out, v, indent);
            }
        }
        ExprKind::Yield { is_inout, value } => {
            out.push_str(if *is_inout { "yield inout " } else { "yield " });
            write_expr(out, value, indent);
        }
        ExprKind::Break { value } => {
            out.push_str("break");
            if let Some(v) = value {
                out.push(' ');
                write_expr(out, v, indent);
            }
        }
        ExprKind::Continue => out.push_str("continue"),
        ExprKind::Cast { expr, ty } => {
            out.push('(');
            write_expr(out, expr, indent);
            out.push_str(" as ");
            write_type_expr(out, ty);
            out.push(')');
        }
        ExprKind::Raw { caps, body } => {
            out.push_str("raw");
            if !caps.is_empty() {
                out.push('(');
                for (i, cap) in caps.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&cap.name);
                }
                out.push(')');
            }
            out.push(' ');
            write_block(out, body, indent);
        }
        ExprKind::Catch {
            expr,
            err_binding,
            handler,
        } => {
            write_expr(out, expr, indent);
            out.push_str(" catch ");
            if let Some(binding) = err_binding {
                let _ = write!(out, "{} => ", binding.name);
            }
            write_expr(out, handler, indent);
        }
        _ => out.push_str("()"),
    }
}

fn write_expr_type_args(out: &mut String, type_args: &[TypeArg]) {
    if type_args.is_empty() {
        return;
    }
    out.push_str(".[");
    for (i, arg) in type_args.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        match arg {
            TypeArg::Type(t) => write_type_expr(out, t),
            TypeArg::ConstExpr(e) => write_expr(out, e, 0),
        }
    }
    out.push(']');
}

fn write_call_args(out: &mut String, args: &[CallArg], indent: usize) {
    out.push('(');
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_expr(out, &arg.expr, indent);
    }
    out.push(')');
}
