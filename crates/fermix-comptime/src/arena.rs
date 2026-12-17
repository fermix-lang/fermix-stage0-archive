//! Compile-time generator for tombstone-free, compacting generational `Arena[T]` definitions.
//!
//! Each generated Arena consists of:
//! 1. A `frozen struct <Elem>Handle { pub index: u32, pub gen: u32 }` generational handle.
//! 2. A `frozen struct <Elem>Arena_<Cap>` combining dense element storage with sparse-to-dense
//!    indirection tables and generation counters so `compact()` can eliminate tombstone retention
//!    without invalidating live handles.
//! 3. An `impl <Elem>Arena_<Cap>` block providing `is_valid`, `live_count`, `tombstone_count`,
//!    `remove`, and `compact()`.

use crate::error::ComptimeError;
use crate::render::render_item;
use crate::soa::is_valid_ident;
use fermix_syntax::Span;
use fermix_syntax::ast::{
    AssignOp, BinaryOp, Block, Expr, ExprKind, FieldDecl, FnDecl, Ident, ImplDecl, Item, ItemKind,
    LayoutModifier, Literal, Param, ParamMode, Stmt, StmtKind, StructDecl, TypeExpr, TypeKind,
    TypePath, UnaryOp, Visibility,
};

/// Complete set of AST items produced by [`expand_arena_struct`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArenaExpansion {
    /// Element struct name (e.g. `"Particle"`).
    pub elem_struct_name: String,
    /// Compile-time fixed capacity.
    pub capacity: usize,
    /// Generational handle struct: `frozen struct <Elem>Handle { pub index: u32, pub gen: u32 }`.
    pub handle_struct: StructDecl,
    /// Arena storage struct: `frozen struct <Elem>Arena_<Cap> { ... }`.
    pub arena_struct: StructDecl,
    /// Inherent `impl <Elem>Arena_<Cap>` containing `compact()` and handle/tombstone operations.
    pub impl_block: ImplDecl,
}

impl ArenaExpansion {
    /// Converts the generated definitions into top-level `pub` [`Item`]s.
    pub fn to_items(&self) -> Vec<Item> {
        let span = Span::default();
        vec![
            Item {
                attrs: Vec::new(),
                vis: Visibility::Pub(span),
                kind: ItemKind::Struct(self.handle_struct.clone()),
                span,
            },
            Item {
                attrs: Vec::new(),
                vis: Visibility::Pub(span),
                kind: ItemKind::Struct(self.arena_struct.clone()),
                span,
            },
            Item {
                attrs: Vec::new(),
                vis: Visibility::Private,
                kind: ItemKind::Impl(self.impl_block.clone()),
                span,
            },
        ]
    }

    /// Consumes `self` and returns the generated top-level [`Item`]s.
    pub fn into_items(self) -> Vec<Item> {
        let span = Span::default();
        vec![
            Item {
                attrs: Vec::new(),
                vis: Visibility::Pub(span),
                kind: ItemKind::Struct(self.handle_struct),
                span,
            },
            Item {
                attrs: Vec::new(),
                vis: Visibility::Pub(span),
                kind: ItemKind::Struct(self.arena_struct),
                span,
            },
            Item {
                attrs: Vec::new(),
                vis: Visibility::Private,
                kind: ItemKind::Impl(self.impl_block),
                span,
            },
        ]
    }

    /// Renders all generated Arena items into valid Fermix v0.1 source code.
    pub fn render_fermix(&self) -> String {
        let mut out = String::new();
        for (idx, item) in self.to_items().iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&render_item(item));
        }
        out
    }
}

/// Generates a standard generational `Arena[T]` with `compact()` tombstone-reclamation support
/// for element type `elem_struct_name` and fixed capacity `cap`.
pub fn expand_arena_struct(
    elem_struct_name: &str,
    cap: usize,
) -> Result<ArenaExpansion, ComptimeError> {
    let span = Span::default();

    if !is_valid_ident(elem_struct_name) {
        return Err(ComptimeError::InvalidIdentifier {
            name: elem_struct_name.to_string(),
            span,
        });
    }

    if cap == 0 {
        return Err(ComptimeError::InvalidCapacity {
            construct: "Arena",
            cap,
            reason: "capacity must be greater than 0",
            span,
        });
    }

    if u32::try_from(cap).is_err() {
        return Err(ComptimeError::InvalidCapacity {
            construct: "Arena",
            cap,
            reason: "capacity must fit in u32 for 32-bit generational handles",
            span,
        });
    }

    let handle_name = format!("{elem_struct_name}Handle");
    let arena_name = format!("{elem_struct_name}Arena_{cap}");

    let handle_struct = StructDecl {
        layout: LayoutModifier::Frozen,
        name: ident(&handle_name),
        generics: Vec::new(),
        where_clause: Vec::new(),
        fields: vec![
            pub_field("index", path_ty("u32")),
            pub_field("gen", path_ty("u32")),
        ],
        span,
    };

    let arena_struct = StructDecl {
        layout: LayoutModifier::Frozen,
        name: ident(&arena_name),
        generics: Vec::new(),
        where_clause: Vec::new(),
        fields: vec![
            pub_field("slots", array_ty(path_ty(elem_struct_name), cap)),
            pub_field("generations", array_ty(path_ty("u32"), cap)),
            pub_field("alive", array_ty(path_ty("bool"), cap)),
            pub_field("sparse_to_dense", array_ty(path_ty("u32"), cap)),
            pub_field("dense_to_sparse", array_ty(path_ty("u32"), cap)),
            pub_field("len", path_ty("u32")),
            pub_field("tombstones", path_ty("u32")),
            pub_field("capacity", path_ty("u32")),
        ],
        span,
    };

    let impl_block = ImplDecl {
        generics: Vec::new(),
        interface: None,
        target: path_ty(&arena_name),
        where_clause: Vec::new(),
        items: vec![
            pub_method(build_is_valid_fn(&arena_name, &handle_name)),
            pub_method(build_live_count_fn(&arena_name)),
            pub_method(build_tombstone_count_fn(&arena_name)),
            pub_method(build_remove_fn(&arena_name, &handle_name)),
            pub_method(build_compact_fn(&arena_name)),
        ],
        span,
    };

    Ok(ArenaExpansion {
        elem_struct_name: elem_struct_name.to_string(),
        capacity: cap,
        handle_struct,
        arena_struct,
        impl_block,
    })
}

fn build_is_valid_fn(arena_name: &str, handle_name: &str) -> FnDecl {
    let span = Span::default();
    let in_bounds = bin(
        BinaryOp::Lt,
        field_expr(var_expr("handle"), "index"),
        field_expr(var_expr("self"), "capacity"),
    );
    let is_alive = index_expr(
        field_expr(var_expr("self"), "alive"),
        field_expr(var_expr("handle"), "index"),
    );
    let gen_matches = bin(
        BinaryOp::Eq,
        index_expr(
            field_expr(var_expr("self"), "generations"),
            field_expr(var_expr("handle"), "index"),
        ),
        field_expr(var_expr("handle"), "gen"),
    );
    let cond = bin(
        BinaryOp::And,
        bin(BinaryOp::And, in_bounds, is_alive),
        gen_matches,
    );

    FnDecl {
        is_comptime: false,
        name: ident("is_valid"),
        generics: Vec::new(),
        params: vec![
            param(ParamMode::Let, "self", path_ty(arena_name)),
            param(ParamMode::Let, "handle", path_ty(handle_name)),
        ],
        ret_type: Some(path_ty("bool")),
        error_type: None,
        using_clause: Vec::new(),
        where_clause: Vec::new(),
        body: Some(Block {
            stmts: vec![expr_stmt(Expr::new(
                ExprKind::Return {
                    value: Some(Box::new(cond)),
                },
                span,
            ))],
            tail: None,
            span,
        }),
        span,
    }
}

fn build_live_count_fn(arena_name: &str) -> FnDecl {
    let span = Span::default();
    FnDecl {
        is_comptime: false,
        name: ident("live_count"),
        generics: Vec::new(),
        params: vec![param(ParamMode::Let, "self", path_ty(arena_name))],
        ret_type: Some(path_ty("u32")),
        error_type: None,
        using_clause: Vec::new(),
        where_clause: Vec::new(),
        body: Some(Block {
            stmts: vec![expr_stmt(Expr::new(
                ExprKind::Return {
                    value: Some(Box::new(field_expr(var_expr("self"), "len"))),
                },
                span,
            ))],
            tail: None,
            span,
        }),
        span,
    }
}

fn build_tombstone_count_fn(arena_name: &str) -> FnDecl {
    let span = Span::default();
    FnDecl {
        is_comptime: false,
        name: ident("tombstone_count"),
        generics: Vec::new(),
        params: vec![param(ParamMode::Let, "self", path_ty(arena_name))],
        ret_type: Some(path_ty("u32")),
        error_type: None,
        using_clause: Vec::new(),
        where_clause: Vec::new(),
        body: Some(Block {
            stmts: vec![expr_stmt(Expr::new(
                ExprKind::Return {
                    value: Some(Box::new(field_expr(var_expr("self"), "tombstones"))),
                },
                span,
            ))],
            tail: None,
            span,
        }),
        span,
    }
}

fn build_remove_fn(arena_name: &str, handle_name: &str) -> FnDecl {
    let span = Span::default();
    let idx = field_expr(var_expr("handle"), "index");

    let out_of_bounds_or_dead = bin(
        BinaryOp::Or,
        bin(
            BinaryOp::Ge,
            idx.clone(),
            field_expr(var_expr("self"), "capacity"),
        ),
        bin(
            BinaryOp::Or,
            Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(index_expr(
                        field_expr(var_expr("self"), "alive"),
                        idx.clone(),
                    )),
                },
                span,
            ),
            bin(
                BinaryOp::Ne,
                index_expr(field_expr(var_expr("self"), "generations"), idx.clone()),
                field_expr(var_expr("handle"), "gen"),
            ),
        ),
    );

    let guard_if = Expr::new(
        ExprKind::If {
            is_comptime: false,
            cond: Box::new(out_of_bounds_or_dead),
            then_branch: Block {
                stmts: vec![expr_stmt(Expr::new(
                    ExprKind::Return {
                        value: Some(Box::new(bool_lit(false))),
                    },
                    span,
                ))],
                tail: None,
                span,
            },
            else_branch: None,
        },
        span,
    );

    let stmts = vec![
        Stmt::new(
            StmtKind::Expr {
                expr: guard_if,
                has_semi: false,
            },
            span,
        ),
        assign_stmt(
            AssignOp::Assign,
            index_expr(field_expr(var_expr("self"), "alive"), idx.clone()),
            bool_lit(false),
        ),
        assign_stmt(
            AssignOp::AddAssign,
            index_expr(field_expr(var_expr("self"), "generations"), idx),
            int_lit(1),
        ),
        assign_stmt(
            AssignOp::AddAssign,
            field_expr(var_expr("self"), "tombstones"),
            int_lit(1),
        ),
        expr_stmt(Expr::new(
            ExprKind::Return {
                value: Some(Box::new(bool_lit(true))),
            },
            span,
        )),
    ];

    FnDecl {
        is_comptime: false,
        name: ident("remove"),
        generics: Vec::new(),
        params: vec![
            param(ParamMode::Inout, "self", path_ty(arena_name)),
            param(ParamMode::Let, "handle", path_ty(handle_name)),
        ],
        ret_type: Some(path_ty("bool")),
        error_type: None,
        using_clause: Vec::new(),
        where_clause: Vec::new(),
        body: Some(Block {
            stmts,
            tail: None,
            span,
        }),
        span,
    }
}

/// Generates `pub fn compact(inout self: <Arena>) -> u32`, sliding live dense slots forward
/// to eliminate tombstones, updating `sparse_to_dense` & `dense_to_sparse`, resetting
/// `self.tombstones = 0`, and returning the number of reclaimed tombstones.
fn build_compact_fn(arena_name: &str) -> FnDecl {
    let span = Span::default();

    let reclaimed_var = Stmt::new(
        StmtKind::Var {
            name: ident("reclaimed"),
            ty: Some(path_ty("u32")),
            value: field_expr(var_expr("self"), "tombstones"),
        },
        span,
    );
    let write_idx_var = Stmt::new(
        StmtKind::Var {
            name: ident("write_idx"),
            ty: Some(path_ty("u32")),
            value: int_lit(0),
        },
        span,
    );
    let read_idx_var = Stmt::new(
        StmtKind::Var {
            name: ident("read_idx"),
            ty: Some(path_ty("u32")),
            value: int_lit(0),
        },
        span,
    );

    let sparse_id_var = Stmt::new(
        StmtKind::Var {
            name: ident("sparse_id"),
            ty: Some(path_ty("u32")),
            value: index_expr(
                field_expr(var_expr("self"), "dense_to_sparse"),
                var_expr("read_idx"),
            ),
        },
        span,
    );

    let relocate_if = Expr::new(
        ExprKind::If {
            is_comptime: false,
            cond: Box::new(bin(
                BinaryOp::Ne,
                var_expr("write_idx"),
                var_expr("read_idx"),
            )),
            then_branch: Block {
                stmts: vec![
                    assign_stmt(
                        AssignOp::Assign,
                        index_expr(field_expr(var_expr("self"), "slots"), var_expr("write_idx")),
                        index_expr(field_expr(var_expr("self"), "slots"), var_expr("read_idx")),
                    ),
                    assign_stmt(
                        AssignOp::Assign,
                        index_expr(
                            field_expr(var_expr("self"), "dense_to_sparse"),
                            var_expr("write_idx"),
                        ),
                        var_expr("sparse_id"),
                    ),
                    assign_stmt(
                        AssignOp::Assign,
                        index_expr(
                            field_expr(var_expr("self"), "sparse_to_dense"),
                            var_expr("sparse_id"),
                        ),
                        var_expr("write_idx"),
                    ),
                ],
                tail: None,
                span,
            },
            else_branch: None,
        },
        span,
    );

    let alive_if = Expr::new(
        ExprKind::If {
            is_comptime: false,
            cond: Box::new(index_expr(
                field_expr(var_expr("self"), "alive"),
                var_expr("sparse_id"),
            )),
            then_branch: Block {
                stmts: vec![
                    Stmt::new(
                        StmtKind::Expr {
                            expr: relocate_if,
                            has_semi: false,
                        },
                        span,
                    ),
                    assign_stmt(AssignOp::AddAssign, var_expr("write_idx"), int_lit(1)),
                ],
                tail: None,
                span,
            },
            else_branch: None,
        },
        span,
    );

    let compact_loop = Expr::new(
        ExprKind::While {
            cond: Box::new(bin(
                BinaryOp::Lt,
                var_expr("read_idx"),
                field_expr(var_expr("self"), "len"),
            )),
            body: Block {
                stmts: vec![
                    sparse_id_var,
                    Stmt::new(
                        StmtKind::Expr {
                            expr: alive_if,
                            has_semi: false,
                        },
                        span,
                    ),
                    assign_stmt(AssignOp::AddAssign, var_expr("read_idx"), int_lit(1)),
                ],
                tail: None,
                span,
            },
        },
        span,
    );

    let stmts = vec![
        reclaimed_var,
        write_idx_var,
        read_idx_var,
        Stmt::new(
            StmtKind::Expr {
                expr: compact_loop,
                has_semi: false,
            },
            span,
        ),
        assign_stmt(
            AssignOp::Assign,
            field_expr(var_expr("self"), "len"),
            var_expr("write_idx"),
        ),
        assign_stmt(
            AssignOp::Assign,
            field_expr(var_expr("self"), "tombstones"),
            int_lit(0),
        ),
        expr_stmt(Expr::new(
            ExprKind::Return {
                value: Some(Box::new(var_expr("reclaimed"))),
            },
            span,
        )),
    ];

    FnDecl {
        is_comptime: false,
        name: ident("compact"),
        generics: Vec::new(),
        params: vec![param(ParamMode::Inout, "self", path_ty(arena_name))],
        ret_type: Some(path_ty("u32")),
        error_type: None,
        using_clause: Vec::new(),
        where_clause: Vec::new(),
        body: Some(Block {
            stmts,
            tail: None,
            span,
        }),
        span,
    }
}

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::default())
}

fn path_ty(name: &str) -> TypeExpr {
    let span = Span::default();
    TypeExpr::new(
        TypeKind::Path(TypePath {
            segments: vec![ident(name)],
            args: Vec::new(),
            span,
        }),
        span,
    )
}

fn array_ty(elem: TypeExpr, len: usize) -> TypeExpr {
    let span = Span::default();
    TypeExpr::new(
        TypeKind::Array {
            elem: Box::new(elem),
            len: Box::new(int_lit(len)),
        },
        span,
    )
}

fn pub_field(name: &str, ty: TypeExpr) -> FieldDecl {
    FieldDecl {
        attrs: Vec::new(),
        is_pub: true,
        name: ident(name),
        ty,
        span: Span::default(),
    }
}

fn pub_method(decl: FnDecl) -> Item {
    let span = Span::default();
    Item {
        attrs: Vec::new(),
        vis: Visibility::Pub(span),
        kind: ItemKind::Fn(decl),
        span,
    }
}

fn param(mode: ParamMode, name: &str, ty: TypeExpr) -> Param {
    Param {
        mode,
        name: ident(name),
        ty,
        span: Span::default(),
    }
}

fn var_expr(name: &str) -> Expr {
    Expr::new(
        ExprKind::Path {
            segments: vec![ident(name)],
            type_args: Vec::new(),
        },
        Span::default(),
    )
}

fn int_lit(v: usize) -> Expr {
    Expr::new(
        ExprKind::Literal(Literal::Int(v.to_string())),
        Span::default(),
    )
}

fn bool_lit(v: bool) -> Expr {
    Expr::new(ExprKind::Literal(Literal::Bool(v)), Span::default())
}

fn field_expr(receiver: Expr, field: &str) -> Expr {
    Expr::new(
        ExprKind::Field {
            receiver: Box::new(receiver),
            field: ident(field),
        },
        Span::default(),
    )
}

fn index_expr(receiver: Expr, index: Expr) -> Expr {
    Expr::new(
        ExprKind::Index {
            receiver: Box::new(receiver),
            index: Box::new(index),
        },
        Span::default(),
    )
}

fn bin(op: BinaryOp, lhs: Expr, rhs: Expr) -> Expr {
    Expr::new(
        ExprKind::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        Span::default(),
    )
}

fn expr_stmt(expr: Expr) -> Stmt {
    Stmt::new(
        StmtKind::Expr {
            expr,
            has_semi: true,
        },
        Span::default(),
    )
}

fn assign_stmt(op: AssignOp, target: Expr, value: Expr) -> Stmt {
    let span = Span::default();
    expr_stmt(Expr::new(
        ExprKind::Assign {
            op,
            target: Box::new(target),
            value: Box::new(value),
        },
        span,
    ))
}
