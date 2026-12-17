//! Deterministic, fuel-limited `comptime` evaluator and constant folder.

use crate::arena::{ArenaExpansion, expand_arena_struct};
use crate::error::ComptimeError;
use crate::soa::{expand_soa_struct, reflect_struct};
use crate::value::{ComptimeValue, StructReflection, parse_int_literal};
use fermix_syntax::Span;
use fermix_syntax::ast::{
    AssignOp, BinaryOp, Block, CallArg, ConstDecl, Expr, ExprKind, FnDecl, Item, ItemKind,
    LayoutModifier, Literal, ModuleFile, Pattern, PatternKind, Stmt, StmtKind, StructDecl, UnaryOp,
};
use std::collections::BTreeMap;

/// Default deterministic fuel budget for compile-time evaluation.
pub const DEFAULT_FUEL_LIMIT: u64 = 10_000;

/// Default maximum recursion depth for `comptime fn` calls.
pub const DEFAULT_MAX_RECURSION_DEPTH: usize = 64;

/// Configuration parameters controlling determinism and termination bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComptimeConfig {
    /// Maximum number of evaluation steps permitted before returning [`ComptimeError::FuelExhausted`].
    pub fuel_limit: u64,
    /// Maximum nested `comptime fn` call depth permitted before returning [`ComptimeError::RecursionLimitExceeded`].
    pub max_recursion_depth: usize,
}

impl Default for ComptimeConfig {
    fn default() -> Self {
        Self {
            fuel_limit: DEFAULT_FUEL_LIMIT,
            max_recursion_depth: DEFAULT_MAX_RECURSION_DEPTH,
        }
    }
}

#[derive(Debug, Clone)]
struct Binding {
    value: ComptimeValue,
    mutable: bool,
}

enum ControlFlow {
    Value(ComptimeValue),
    Break(Option<ComptimeValue>),
    Continue,
    Return(ComptimeValue),
}

/// Deterministic, fuel-limited compile-time evaluation and metaprogramming engine.
#[derive(Debug, Clone)]
pub struct ComptimeEngine {
    config: ComptimeConfig,
    steps_used: u64,
    recursion_depth: usize,
    structs: BTreeMap<String, StructDecl>,
    consts: BTreeMap<String, ComptimeValue>,
    fns: BTreeMap<String, FnDecl>,
    scopes: Vec<BTreeMap<String, Binding>>,
}

impl Default for ComptimeEngine {
    fn default() -> Self {
        Self::new(ComptimeConfig::default())
    }
}

impl ComptimeEngine {
    /// Creates a new engine with the specified configuration.
    pub fn new(config: ComptimeConfig) -> Self {
        Self {
            config,
            steps_used: 0,
            recursion_depth: 0,
            structs: BTreeMap::new(),
            consts: BTreeMap::new(),
            fns: BTreeMap::new(),
            scopes: Vec::new(),
        }
    }

    /// Convenience constructor setting a custom fuel limit.
    pub fn with_fuel_limit(fuel_limit: u64) -> Self {
        Self::new(ComptimeConfig {
            fuel_limit,
            ..ComptimeConfig::default()
        })
    }

    /// Returns the active configuration.
    pub const fn config(&self) -> ComptimeConfig {
        self.config
    }

    /// Returns the number of fuel steps consumed so far.
    pub const fn steps_used(&self) -> u64 {
        self.steps_used
    }

    /// Returns the remaining fuel budget.
    pub const fn remaining_fuel(&self) -> u64 {
        self.config.fuel_limit.saturating_sub(self.steps_used)
    }

    /// Resets the step counter back to zero without clearing registered items.
    pub fn reset_fuel(&mut self) {
        self.steps_used = 0;
    }

    /// Registers a parsed [`StructDecl`] for type reflection and `SoA` expansion.
    pub fn register_struct(&mut self, decl: StructDecl) {
        self.structs.insert(decl.name.name.clone(), decl);
    }

    /// Registers a `comptime fn` declaration for compile-time invocation.
    pub fn register_fn(&mut self, decl: FnDecl) {
        self.fns.insert(decl.name.name.clone(), decl);
    }

    /// Registers a named compile-time constant value.
    pub fn register_const(&mut self, name: impl Into<String>, value: ComptimeValue) {
        self.consts.insert(name.into(), value);
    }

    /// Looks up a previously evaluated compile-time constant by name.
    pub fn get_const(&self, name: &str) -> Option<&ComptimeValue> {
        self.consts.get(name)
    }

    /// Looks up a registered [`StructDecl`] by name.
    pub fn get_struct(&self, name: &str) -> Option<&StructDecl> {
        self.structs.get(name)
    }

    /// Registers all structs, `comptime fn`s, and evaluates all `comptime const` / `const`
    /// declarations in a parsed [`ModuleFile`].
    pub fn register_module(&mut self, module: &ModuleFile) -> Result<(), ComptimeError> {
        // First pass: register structs and comptime functions so constants can reference them.
        for item in &module.items {
            match &item.kind {
                ItemKind::Struct(s) => self.register_struct(s.clone()),
                ItemKind::Fn(f) if f.is_comptime => self.register_fn(f.clone()),
                _ => {}
            }
        }

        // Second pass: evaluate module-level constants in declaration order.
        for item in &module.items {
            if let ItemKind::Const(c) = &item.kind {
                let value = self.eval_expr(&c.value)?;
                self.register_const(c.name.name.clone(), value);
            }
        }

        Ok(())
    }

    /// Reflects a registered struct by name (`T.fields` metadata).
    pub fn reflect_struct(&self, name: &str) -> Result<StructReflection, ComptimeError> {
        let decl = self
            .structs
            .get(name)
            .ok_or_else(|| ComptimeError::UndefinedSymbol {
                name: name.to_string(),
                span: Span::default(),
            })?;
        Ok(reflect_struct(decl))
    }

    /// Expands a registered `frozen struct` into its `SoA(StructName, Count)` AST representation.
    pub fn expand_soa(
        &mut self,
        struct_name: &str,
        count: usize,
    ) -> Result<StructDecl, ComptimeError> {
        self.consume_fuel(Span::default())?;
        let decl = self
            .structs
            .get(struct_name)
            .ok_or_else(|| ComptimeError::UndefinedSymbol {
                name: struct_name.to_string(),
                span: Span::default(),
            })?;
        expand_soa_struct(decl, count)
    }

    /// Generates a standard generational `Arena[T]` with `compact()` for `elem_struct_name`.
    pub fn expand_arena(
        &mut self,
        elem_struct_name: &str,
        cap: usize,
    ) -> Result<ArenaExpansion, ComptimeError> {
        self.consume_fuel(Span::default())?;
        expand_arena_struct(elem_struct_name, cap)
    }

    /// Evaluates a single AST expression under the active fuel limit.
    pub fn eval_expr(&mut self, expr: &Expr) -> Result<ComptimeValue, ComptimeError> {
        match self.eval_expr_cf(expr)? {
            ControlFlow::Value(v) | ControlFlow::Return(v) => Ok(v),
            ControlFlow::Break(v) => Ok(v.unwrap_or(ComptimeValue::Unit)),
            ControlFlow::Continue => Ok(ComptimeValue::Unit),
        }
    }

    /// Evaluates a block expression under the active fuel limit.
    pub fn eval_block(&mut self, block: &Block) -> Result<ComptimeValue, ComptimeError> {
        match self.eval_block_cf(block)? {
            ControlFlow::Value(v) | ControlFlow::Return(v) => Ok(v),
            ControlFlow::Break(v) => Ok(v.unwrap_or(ComptimeValue::Unit)),
            ControlFlow::Continue => Ok(ComptimeValue::Unit),
        }
    }

    /// Performs compile-time constant folding on an AST expression, simplifying constant
    /// integer/boolean arithmetic, comparisons, `comptime if`, and `comptime { ... }` blocks
    /// into literal AST nodes where possible.
    pub fn fold_expr(&mut self, expr: &Expr) -> Result<Expr, ComptimeError> {
        self.consume_fuel(expr.span)?;
        match &expr.kind {
            ExprKind::Comptime { body } => {
                let val = self.eval_block(body)?;
                Ok(value_to_expr(&val, expr.span).unwrap_or_else(|| expr.clone()))
            }
            ExprKind::If {
                is_comptime: true,
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_val = self.eval_expr(cond)?.as_bool(cond.span)?;
                if cond_val {
                    let folded_block = self.fold_block(then_branch)?;
                    Ok(simplify_single_expr_block(folded_block, expr.span))
                } else if let Some(eb) = else_branch {
                    self.fold_expr(eb)
                } else {
                    Ok(Expr::new(ExprKind::TupleLit(Vec::new()), expr.span))
                }
            }
            ExprKind::If {
                is_comptime: false,
                cond,
                then_branch,
                else_branch,
            } => {
                let folded_cond = self.fold_expr(cond)?;
                let folded_then = self.fold_block(then_branch)?;
                let folded_else = match else_branch {
                    Some(eb) => Some(Box::new(self.fold_expr(eb)?)),
                    None => None,
                };
                Ok(Expr::new(
                    ExprKind::If {
                        is_comptime: false,
                        cond: Box::new(folded_cond),
                        then_branch: folded_then,
                        else_branch: folded_else,
                    },
                    expr.span,
                ))
            }
            ExprKind::Unary { op, expr: inner } => {
                let folded_inner = self.fold_expr(inner)?;
                let candidate = Expr::new(
                    ExprKind::Unary {
                        op: *op,
                        expr: Box::new(folded_inner.clone()),
                    },
                    expr.span,
                );
                if is_const_literal(&folded_inner) {
                    let val = self.eval_expr(&candidate)?;
                    if let Some(lit_expr) = value_to_expr(&val, expr.span) {
                        return Ok(lit_expr);
                    }
                }
                Ok(candidate)
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let folded_lhs = self.fold_expr(lhs)?;
                if *op == BinaryOp::And
                    && matches!(folded_lhs.kind, ExprKind::Literal(Literal::Bool(false)))
                {
                    return Ok(Expr::new(
                        ExprKind::Literal(Literal::Bool(false)),
                        expr.span,
                    ));
                }
                if *op == BinaryOp::Or
                    && matches!(folded_lhs.kind, ExprKind::Literal(Literal::Bool(true)))
                {
                    return Ok(Expr::new(ExprKind::Literal(Literal::Bool(true)), expr.span));
                }
                let folded_rhs = self.fold_expr(rhs)?;
                let candidate = Expr::new(
                    ExprKind::Binary {
                        op: *op,
                        lhs: Box::new(folded_lhs.clone()),
                        rhs: Box::new(folded_rhs.clone()),
                    },
                    expr.span,
                );
                if is_const_literal(&folded_lhs) && is_const_literal(&folded_rhs) {
                    let val = self.eval_expr(&candidate)?;
                    if let Some(lit_expr) = value_to_expr(&val, expr.span) {
                        return Ok(lit_expr);
                    }
                }
                Ok(candidate)
            }
            ExprKind::Path {
                segments,
                type_args,
            } if segments.len() == 1 && type_args.is_empty() => {
                if let Some(val) = self.consts.get(&segments[0].name)
                    && let Some(lit_expr) = value_to_expr(val, expr.span)
                {
                    return Ok(lit_expr);
                }
                Ok(expr.clone())
            }
            ExprKind::Block(block) => {
                let folded = self.fold_block(block)?;
                Ok(Expr::new(ExprKind::Block(folded), expr.span))
            }
            ExprKind::Return { value } => {
                let folded_val = match value {
                    Some(v) => Some(Box::new(self.fold_expr(v)?)),
                    None => None,
                };
                Ok(Expr::new(ExprKind::Return { value: folded_val }, expr.span))
            }
            ExprKind::Yield { is_inout, value } => {
                let folded_val = Box::new(self.fold_expr(value)?);
                Ok(Expr::new(
                    ExprKind::Yield {
                        is_inout: *is_inout,
                        value: folded_val,
                    },
                    expr.span,
                ))
            }
            _ => Ok(expr.clone()),
        }
    }

    /// Folds constant expressions, `comptime if` branches, and `comptime` blocks across a module.
    pub fn fold_module(&mut self, module: &ModuleFile) -> Result<ModuleFile, ComptimeError> {
        self.register_module(module)?;
        let mut folded_items = Vec::with_capacity(module.items.len());
        for item in &module.items {
            folded_items.push(self.fold_item(item)?);
        }
        Ok(ModuleFile {
            module_decl: module.module_decl.clone(),
            imports: module.imports.clone(),
            items: folded_items,
            span: module.span,
        })
    }

    fn fold_item(&mut self, item: &Item) -> Result<Item, ComptimeError> {
        let kind = match &item.kind {
            ItemKind::Const(c) => {
                let folded_value = self.fold_expr(&c.value)?;
                ItemKind::Const(ConstDecl {
                    is_comptime: c.is_comptime,
                    name: c.name.clone(),
                    ty: c.ty.clone(),
                    value: folded_value,
                    span: c.span,
                })
            }
            ItemKind::Fn(f) => {
                let folded_body = match &f.body {
                    Some(b) => Some(self.fold_block(b)?),
                    None => None,
                };
                let mut cloned = f.clone();
                cloned.body = folded_body;
                ItemKind::Fn(cloned)
            }
            ItemKind::Subscript(s) => {
                let folded_body = match &s.body {
                    Some(b) => Some(self.fold_block(b)?),
                    None => None,
                };
                let mut cloned = s.clone();
                cloned.body = folded_body;
                ItemKind::Subscript(cloned)
            }
            other => other.clone(),
        };
        Ok(Item {
            attrs: item.attrs.clone(),
            vis: item.vis.clone(),
            kind,
            span: item.span,
        })
    }

    fn fold_block(&mut self, block: &Block) -> Result<Block, ComptimeError> {
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for stmt in &block.stmts {
            let kind = match &stmt.kind {
                StmtKind::Let { pattern, ty, value } => StmtKind::Let {
                    pattern: pattern.clone(),
                    ty: ty.clone(),
                    value: self.fold_expr(value)?,
                },
                StmtKind::Var { name, ty, value } => StmtKind::Var {
                    name: name.clone(),
                    ty: ty.clone(),
                    value: self.fold_expr(value)?,
                },
                StmtKind::Expr { expr, has_semi } => StmtKind::Expr {
                    expr: self.fold_expr(expr)?,
                    has_semi: *has_semi,
                },
                other => other.clone(),
            };
            stmts.push(Stmt::new(kind, stmt.span));
        }
        let tail = match &block.tail {
            Some(t) => Some(Box::new(self.fold_expr(t)?)),
            None => None,
        };
        Ok(Block {
            stmts,
            tail,
            span: block.span,
        })
    }

    fn consume_fuel(&mut self, span: Span) -> Result<(), ComptimeError> {
        if self.steps_used >= self.config.fuel_limit {
            return Err(ComptimeError::FuelExhausted {
                limit: self.config.fuel_limit,
                steps_used: self.steps_used,
                span,
            });
        }
        self.steps_used += 1;
        Ok(())
    }

    fn push_scope(&mut self) {
        self.scopes.push(BTreeMap::new());
    }

    fn pop_scope(&mut self) {
        let _ = self.scopes.pop();
    }

    fn define_local(&mut self, name: String, value: ComptimeValue, mutable: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, Binding { value, mutable });
        } else {
            let mut scope = BTreeMap::new();
            scope.insert(name, Binding { value, mutable });
            self.scopes.push(scope);
        }
    }

    fn lookup_symbol(&self, name: &str, span: Span) -> Result<ComptimeValue, ComptimeError> {
        for scope in self.scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return Ok(binding.value.clone());
            }
        }
        if let Some(val) = self.consts.get(name) {
            return Ok(val.clone());
        }
        if let Some(decl) = self.structs.get(name) {
            return Ok(ComptimeValue::StructType(reflect_struct(decl)));
        }
        Err(ComptimeError::UndefinedSymbol {
            name: name.to_string(),
            span,
        })
    }

    fn eval_block_cf(&mut self, block: &Block) -> Result<ControlFlow, ComptimeError> {
        self.consume_fuel(block.span)?;
        self.push_scope();
        let result = self.eval_block_inner(block);
        self.pop_scope();
        result
    }

    fn eval_block_inner(&mut self, block: &Block) -> Result<ControlFlow, ComptimeError> {
        for stmt in &block.stmts {
            self.consume_fuel(stmt.span)?;
            match &stmt.kind {
                StmtKind::Let { pattern, value, .. } => {
                    let val = match self.eval_expr_cf(value)? {
                        ControlFlow::Value(v) => v,
                        other => return Ok(other),
                    };
                    self.bind_pattern(pattern, val, false)?;
                }
                StmtKind::Var { name, value, .. } => {
                    let val = match self.eval_expr_cf(value)? {
                        ControlFlow::Value(v) => v,
                        other => return Ok(other),
                    };
                    self.define_local(name.name.clone(), val, true);
                }
                StmtKind::Expr { expr, .. } => match self.eval_expr_cf(expr)? {
                    ControlFlow::Value(_) => {}
                    other => return Ok(other),
                },
                StmtKind::Item(item) => match &item.kind {
                    ItemKind::Struct(s) => self.register_struct(s.clone()),
                    ItemKind::Fn(f) if f.is_comptime => self.register_fn(f.clone()),
                    ItemKind::Const(c) => {
                        let val = self.eval_expr(&c.value)?;
                        self.define_local(c.name.name.clone(), val, false);
                    }
                    _ => {}
                },
                StmtKind::Empty => {}
                StmtKind::Defer { .. } => {
                    return Err(ComptimeError::UnsupportedConstruct {
                        construct: "defer",
                        span: stmt.span,
                    });
                }
            }
        }

        if let Some(tail) = &block.tail {
            self.eval_expr_cf(tail)
        } else {
            Ok(ControlFlow::Value(ComptimeValue::Unit))
        }
    }

    fn bind_pattern(
        &mut self,
        pattern: &Pattern,
        value: ComptimeValue,
        mutable: bool,
    ) -> Result<(), ComptimeError> {
        match &pattern.kind {
            PatternKind::Wildcard => Ok(()),
            PatternKind::Ident(id) => {
                self.define_local(id.name.clone(), value, mutable);
                Ok(())
            }
            _ => Err(ComptimeError::UnsupportedConstruct {
                construct: "complex pattern in comptime binding",
                span: pattern.span,
            }),
        }
    }

    fn eval_expr_cf(&mut self, expr: &Expr) -> Result<ControlFlow, ComptimeError> {
        self.consume_fuel(expr.span)?;
        match &expr.kind {
            ExprKind::Literal(lit) => Ok(ControlFlow::Value(eval_literal(lit, expr.span)?)),
            ExprKind::Path { segments, .. } => {
                if segments.len() == 1 {
                    let val = self.lookup_symbol(&segments[0].name, expr.span)?;
                    Ok(ControlFlow::Value(val))
                } else {
                    Err(ComptimeError::UnsupportedConstruct {
                        construct: "multi-segment path",
                        span: expr.span,
                    })
                }
            }
            ExprKind::Unary { op, expr: inner } => {
                let val = match self.eval_expr_cf(inner)? {
                    ControlFlow::Value(v) => v,
                    other => return Ok(other),
                };
                Ok(ControlFlow::Value(eval_unary(*op, val, expr.span)?))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                // Short-circuiting boolean operators.
                if *op == BinaryOp::And {
                    let l = match self.eval_expr_cf(lhs)? {
                        ControlFlow::Value(v) => v.as_bool(lhs.span)?,
                        other => return Ok(other),
                    };
                    if !l {
                        return Ok(ControlFlow::Value(ComptimeValue::Bool(false)));
                    }
                    let r = match self.eval_expr_cf(rhs)? {
                        ControlFlow::Value(v) => v.as_bool(rhs.span)?,
                        other => return Ok(other),
                    };
                    return Ok(ControlFlow::Value(ComptimeValue::Bool(r)));
                }
                if *op == BinaryOp::Or {
                    let l = match self.eval_expr_cf(lhs)? {
                        ControlFlow::Value(v) => v.as_bool(lhs.span)?,
                        other => return Ok(other),
                    };
                    if l {
                        return Ok(ControlFlow::Value(ComptimeValue::Bool(true)));
                    }
                    let r = match self.eval_expr_cf(rhs)? {
                        ControlFlow::Value(v) => v.as_bool(rhs.span)?,
                        other => return Ok(other),
                    };
                    return Ok(ControlFlow::Value(ComptimeValue::Bool(r)));
                }

                let l = match self.eval_expr_cf(lhs)? {
                    ControlFlow::Value(v) => v,
                    other => return Ok(other),
                };
                let r = match self.eval_expr_cf(rhs)? {
                    ControlFlow::Value(v) => v,
                    other => return Ok(other),
                };
                Ok(ControlFlow::Value(eval_binary(*op, l, r, expr.span)?))
            }
            ExprKind::Assign { op, target, value } => {
                let rhs = match self.eval_expr_cf(value)? {
                    ControlFlow::Value(v) => v,
                    other => return Ok(other),
                };
                self.eval_assign(*op, target, rhs, expr.span)?;
                Ok(ControlFlow::Value(ComptimeValue::Unit))
            }
            ExprKind::Field { receiver, field } => {
                let recv = match self.eval_expr_cf(receiver)? {
                    ControlFlow::Value(v) => v,
                    other => return Ok(other),
                };
                Ok(ControlFlow::Value(eval_field(
                    recv,
                    &field.name,
                    expr.span,
                )?))
            }
            ExprKind::Index { receiver, index } => {
                let recv = match self.eval_expr_cf(receiver)? {
                    ControlFlow::Value(v) => v,
                    other => return Ok(other),
                };
                let idx = match self.eval_expr_cf(index)? {
                    ControlFlow::Value(v) => v.as_usize(index.span)?,
                    other => return Ok(other),
                };
                match recv {
                    ComptimeValue::FieldList(fields) => {
                        let item = fields.get(idx).cloned().ok_or_else(|| {
                            ComptimeError::UndefinedField {
                                target: format!("FieldList(len={})", fields.len()),
                                field: idx.to_string(),
                                span: expr.span,
                            }
                        })?;
                        Ok(ControlFlow::Value(ComptimeValue::FieldMeta(item)))
                    }
                    other => Err(ComptimeError::TypeMismatch {
                        expected: "FieldList",
                        found: other.type_name().to_string(),
                        span: receiver.span,
                    }),
                }
            }
            ExprKind::Call { callee, args } => {
                let val = self.eval_call(callee, args, expr.span)?;
                Ok(ControlFlow::Value(val))
            }
            ExprKind::BuiltinCall { name, args, .. } => {
                let val = self.eval_builtin(&name.name, args, expr.span)?;
                Ok(ControlFlow::Value(val))
            }
            ExprKind::Block(block) | ExprKind::Comptime { body: block } => {
                self.eval_block_cf(block)
            }
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let cond_val = match self.eval_expr_cf(cond)? {
                    ControlFlow::Value(v) => v.as_bool(cond.span)?,
                    other => return Ok(other),
                };
                if cond_val {
                    self.eval_block_cf(then_branch)
                } else if let Some(eb) = else_branch {
                    self.eval_expr_cf(eb)
                } else {
                    Ok(ControlFlow::Value(ComptimeValue::Unit))
                }
            }
            ExprKind::While { cond, body } => {
                loop {
                    self.consume_fuel(expr.span)?;
                    let c = match self.eval_expr_cf(cond)? {
                        ControlFlow::Value(v) => v.as_bool(cond.span)?,
                        other => return Ok(other),
                    };
                    if !c {
                        break;
                    }
                    match self.eval_block_cf(body)? {
                        ControlFlow::Value(_) | ControlFlow::Continue => {}
                        ControlFlow::Break(v) => {
                            return Ok(ControlFlow::Value(v.unwrap_or(ComptimeValue::Unit)));
                        }
                        ret @ ControlFlow::Return(_) => return Ok(ret),
                    }
                }
                Ok(ControlFlow::Value(ComptimeValue::Unit))
            }
            ExprKind::Loop { max_iters, body } => {
                let limit = match max_iters {
                    Some(m) => match self.eval_expr(m)? {
                        ComptimeValue::Int(n) if n > 0 => Some(n as u64),
                        _ => Some(0),
                    },
                    None => None,
                };
                let mut iter_count: u64 = 0;
                loop {
                    if let Some(max_n) = limit
                        && iter_count >= max_n
                    {
                        break;
                    }
                    iter_count += 1;
                    self.consume_fuel(expr.span)?;
                    match self.eval_block_cf(body)? {
                        ControlFlow::Value(_) | ControlFlow::Continue => {}
                        ControlFlow::Break(v) => {
                            return Ok(ControlFlow::Value(v.unwrap_or(ComptimeValue::Unit)));
                        }
                        ret @ ControlFlow::Return(_) => return Ok(ret),
                    }
                }
                Ok(ControlFlow::Value(ComptimeValue::Unit))
            }
            ExprKind::For {
                binding,
                iter,
                body,
                ..
            } => self.eval_for(binding, iter, body, expr.span),
            ExprKind::Return { value } => {
                let v = match value {
                    Some(inner) => match self.eval_expr_cf(inner)? {
                        ControlFlow::Value(v) => v,
                        other => return Ok(other),
                    },
                    None => ComptimeValue::Unit,
                };
                Ok(ControlFlow::Return(v))
            }
            ExprKind::Break { value } => {
                let v = match value {
                    Some(inner) => match self.eval_expr_cf(inner)? {
                        ControlFlow::Value(v) => Some(v),
                        other => return Ok(other),
                    },
                    None => None,
                };
                Ok(ControlFlow::Break(v))
            }
            ExprKind::Continue => Ok(ControlFlow::Continue),
            ExprKind::TupleLit(items) if items.is_empty() => {
                Ok(ControlFlow::Value(ComptimeValue::Unit))
            }
            _ => Err(ComptimeError::UnsupportedConstruct {
                construct: "expression",
                span: expr.span,
            }),
        }
    }

    fn eval_for(
        &mut self,
        binding: &Pattern,
        iter: &Expr,
        body: &Block,
        span: Span,
    ) -> Result<ControlFlow, ComptimeError> {
        if let ExprKind::Range {
            start,
            end,
            inclusive,
        } = &iter.kind
        {
            let start_expr = start.as_ref().ok_or(ComptimeError::UnsupportedConstruct {
                construct: "open-start range in comptime for",
                span: iter.span,
            })?;
            let end_expr = end.as_ref().ok_or(ComptimeError::UnsupportedConstruct {
                construct: "open-end range in comptime for",
                span: iter.span,
            })?;
            let mut cur = self.eval_expr(start_expr)?.as_int(start_expr.span)?;
            let limit = self.eval_expr(end_expr)?.as_int(end_expr.span)?;

            loop {
                let keep_going = if *inclusive {
                    cur <= limit
                } else {
                    cur < limit
                };
                if !keep_going {
                    break;
                }
                self.consume_fuel(span)?;
                self.push_scope();
                self.bind_pattern(binding, ComptimeValue::Int(cur), false)?;
                let step = self.eval_block_inner(body);
                self.pop_scope();
                match step? {
                    ControlFlow::Value(_) | ControlFlow::Continue => {}
                    ControlFlow::Break(v) => {
                        return Ok(ControlFlow::Value(v.unwrap_or(ComptimeValue::Unit)));
                    }
                    ret @ ControlFlow::Return(_) => return Ok(ret),
                }
                cur = cur.checked_add(1).ok_or(ComptimeError::IntegerOverflow {
                    op: "for range increment",
                    span,
                })?;
            }
            return Ok(ControlFlow::Value(ComptimeValue::Unit));
        }

        let iterable = self.eval_expr(iter)?;
        match iterable {
            ComptimeValue::FieldList(fields) => {
                for field in fields {
                    self.consume_fuel(span)?;
                    self.push_scope();
                    self.bind_pattern(binding, ComptimeValue::FieldMeta(field), false)?;
                    let step = self.eval_block_inner(body);
                    self.pop_scope();
                    match step? {
                        ControlFlow::Value(_) | ControlFlow::Continue => {}
                        ControlFlow::Break(v) => {
                            return Ok(ControlFlow::Value(v.unwrap_or(ComptimeValue::Unit)));
                        }
                        ret @ ControlFlow::Return(_) => return Ok(ret),
                    }
                }
                Ok(ControlFlow::Value(ComptimeValue::Unit))
            }
            other => Err(ComptimeError::TypeMismatch {
                expected: "range or FieldList",
                found: other.type_name().to_string(),
                span: iter.span,
            }),
        }
    }

    fn eval_assign(
        &mut self,
        op: AssignOp,
        target: &Expr,
        rhs: ComptimeValue,
        span: Span,
    ) -> Result<(), ComptimeError> {
        let name = match &target.kind {
            ExprKind::Path { segments, .. } if segments.len() == 1 => &segments[0].name,
            _ => {
                return Err(ComptimeError::InvalidAssignment {
                    message: "assignment target must be a local variable".to_string(),
                    span: target.span,
                });
            }
        };

        for scope in self.scopes.iter_mut().rev() {
            if let Some(binding) = scope.get_mut(name) {
                if !binding.mutable {
                    return Err(ComptimeError::InvalidAssignment {
                        message: format!("cannot assign to immutable `let` binding `{name}`"),
                        span,
                    });
                }
                let new_val = match op {
                    AssignOp::Assign => rhs,
                    AssignOp::AddAssign => {
                        eval_binary(BinaryOp::Add, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::SubAssign => {
                        eval_binary(BinaryOp::Sub, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::MulAssign => {
                        eval_binary(BinaryOp::Mul, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::DivAssign => {
                        eval_binary(BinaryOp::Div, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::RemAssign => {
                        eval_binary(BinaryOp::Rem, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::BitAndAssign => {
                        eval_binary(BinaryOp::BitAnd, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::BitOrAssign => {
                        eval_binary(BinaryOp::BitOr, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::BitXorAssign => {
                        eval_binary(BinaryOp::BitXor, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::ShlAssign => {
                        eval_binary(BinaryOp::Shl, binding.value.clone(), rhs, span)?
                    }
                    AssignOp::ShrAssign => {
                        eval_binary(BinaryOp::Shr, binding.value.clone(), rhs, span)?
                    }
                };
                binding.value = new_val;
                return Ok(());
            }
        }

        Err(ComptimeError::UndefinedSymbol {
            name: name.clone(),
            span: target.span,
        })
    }

    fn eval_call(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
        span: Span,
    ) -> Result<ComptimeValue, ComptimeError> {
        let name = match &callee.kind {
            ExprKind::Path { segments, .. } if segments.len() == 1 => segments[0].name.clone(),
            _ => {
                return Err(ComptimeError::UnsupportedConstruct {
                    construct: "indirect call in comptime",
                    span: callee.span,
                });
            }
        };

        // Built-in compile-time type constructor: `SoA(StructName, Count)`.
        if name == "SoA" {
            return self.eval_soa_call(args, span);
        }

        let func = self
            .fns
            .get(&name)
            .cloned()
            .ok_or_else(|| ComptimeError::UndefinedSymbol {
                name: name.clone(),
                span: callee.span,
            })?;

        if args.len() != func.params.len() {
            return Err(ComptimeError::ArityMismatch {
                callee: name,
                expected: func.params.len(),
                found: args.len(),
                span,
            });
        }

        let mut eval_args = Vec::with_capacity(args.len());
        for arg in args {
            eval_args.push(self.eval_expr(&arg.expr)?);
        }

        if self.recursion_depth >= self.config.max_recursion_depth {
            return Err(ComptimeError::RecursionLimitExceeded {
                limit: self.config.max_recursion_depth,
                fn_name: name,
                span,
            });
        }

        let body = func
            .body
            .as_ref()
            .ok_or(ComptimeError::UnsupportedConstruct {
                construct: "bodyless comptime fn",
                span: func.span,
            })?;

        self.recursion_depth += 1;
        let saved_scopes = std::mem::take(&mut self.scopes);
        self.push_scope();
        for (param, val) in func.params.iter().zip(eval_args) {
            self.define_local(param.name.name.clone(), val, false);
        }
        let result = self.eval_block_inner(body);
        self.scopes = saved_scopes;
        self.recursion_depth -= 1;

        match result? {
            ControlFlow::Value(v) | ControlFlow::Return(v) => Ok(v),
            ControlFlow::Break(v) => Ok(v.unwrap_or(ComptimeValue::Unit)),
            ControlFlow::Continue => Ok(ComptimeValue::Unit),
        }
    }

    fn eval_builtin(
        &mut self,
        name: &str,
        args: &[CallArg],
        span: Span,
    ) -> Result<ComptimeValue, ComptimeError> {
        match name {
            "fields" => {
                if args.len() != 1 {
                    return Err(ComptimeError::ArityMismatch {
                        callee: "@fields".to_string(),
                        expected: 1,
                        found: args.len(),
                        span,
                    });
                }
                match self.eval_expr(&args[0].expr)? {
                    ComptimeValue::StructType(meta) => Ok(ComptimeValue::FieldList(meta.fields)),
                    other => Err(ComptimeError::TypeMismatch {
                        expected: "Type(struct)",
                        found: other.type_name().to_string(),
                        span: args[0].span,
                    }),
                }
            }
            "field_count" => {
                if args.len() != 1 {
                    return Err(ComptimeError::ArityMismatch {
                        callee: "@field_count".to_string(),
                        expected: 1,
                        found: args.len(),
                        span,
                    });
                }
                match self.eval_expr(&args[0].expr)? {
                    ComptimeValue::StructType(meta) => {
                        Ok(ComptimeValue::Int(meta.fields.len() as i128))
                    }
                    other => Err(ComptimeError::TypeMismatch {
                        expected: "Type(struct)",
                        found: other.type_name().to_string(),
                        span: args[0].span,
                    }),
                }
            }
            "soa" => self.eval_soa_call(args, span),
            "compile_error" => {
                if args.len() != 1 {
                    return Err(ComptimeError::ArityMismatch {
                        callee: "@compile_error".to_string(),
                        expected: 1,
                        found: args.len(),
                        span,
                    });
                }
                let msg = match self.eval_expr(&args[0].expr)? {
                    ComptimeValue::Str(s) => s,
                    other => other.to_string(),
                };
                Err(ComptimeError::CompileError { message: msg, span })
            }
            _ => Err(ComptimeError::UndefinedSymbol {
                name: format!("@{name}"),
                span,
            }),
        }
    }

    fn eval_soa_call(
        &mut self,
        args: &[CallArg],
        span: Span,
    ) -> Result<ComptimeValue, ComptimeError> {
        if args.len() != 2 {
            return Err(ComptimeError::ArityMismatch {
                callee: "SoA".to_string(),
                expected: 2,
                found: args.len(),
                span,
            });
        }
        let struct_name = match self.eval_expr(&args[0].expr)? {
            ComptimeValue::StructType(meta) => meta.name,
            ComptimeValue::Str(name) => name,
            other => {
                return Err(ComptimeError::TypeMismatch {
                    expected: "Type(struct)",
                    found: other.type_name().to_string(),
                    span: args[0].span,
                });
            }
        };
        let count = self.eval_expr(&args[1].expr)?.as_usize(args[1].span)?;
        let generated = self.expand_soa(&struct_name, count)?;
        Ok(ComptimeValue::GeneratedStruct(Box::new(generated)))
    }
}

fn eval_literal(lit: &Literal, span: Span) -> Result<ComptimeValue, ComptimeError> {
    match lit {
        Literal::Int(raw) => Ok(ComptimeValue::Int(parse_int_literal(raw, span)?)),
        Literal::Bool(b) => Ok(ComptimeValue::Bool(*b)),
        Literal::String(s) => Ok(ComptimeValue::Str(s.clone())),
        Literal::Char(c) => Ok(ComptimeValue::Char(*c)),
        Literal::Float(_) => Err(ComptimeError::UnsupportedConstruct {
            construct: "floating-point literal in integer comptime evaluator",
            span,
        }),
    }
}

fn eval_unary(op: UnaryOp, val: ComptimeValue, span: Span) -> Result<ComptimeValue, ComptimeError> {
    match op {
        UnaryOp::Neg => {
            let n = val.as_int(span)?;
            let neg = n
                .checked_neg()
                .ok_or(ComptimeError::IntegerOverflow { op: "neg", span })?;
            Ok(ComptimeValue::Int(neg))
        }
        UnaryOp::Not => Ok(ComptimeValue::Bool(!val.as_bool(span)?)),
        UnaryOp::BitNot => Ok(ComptimeValue::Int(!val.as_int(span)?)),
        UnaryOp::Deref => Err(ComptimeError::UnsupportedConstruct {
            construct: "pointer dereference",
            span,
        }),
    }
}

fn eval_binary(
    op: BinaryOp,
    lhs: ComptimeValue,
    rhs: ComptimeValue,
    span: Span,
) -> Result<ComptimeValue, ComptimeError> {
    match op {
        BinaryOp::Add => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            a.checked_add(b)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: "+", span })
        }
        BinaryOp::Sub => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            a.checked_sub(b)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: "-", span })
        }
        BinaryOp::Mul => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            a.checked_mul(b)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: "*", span })
        }
        BinaryOp::Div => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            if b == 0 {
                return Err(ComptimeError::DivisionByZero { span });
            }
            a.checked_div(b)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: "/", span })
        }
        BinaryOp::Rem => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            if b == 0 {
                return Err(ComptimeError::DivisionByZero { span });
            }
            a.checked_rem(b)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: "%", span })
        }
        BinaryOp::BitAnd => Ok(ComptimeValue::Int(lhs.as_int(span)? & rhs.as_int(span)?)),
        BinaryOp::BitOr => Ok(ComptimeValue::Int(lhs.as_int(span)? | rhs.as_int(span)?)),
        BinaryOp::BitXor => Ok(ComptimeValue::Int(lhs.as_int(span)? ^ rhs.as_int(span)?)),
        BinaryOp::Shl => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            let shift = u32::try_from(b)
                .ok()
                .filter(|&s| s < 128)
                .ok_or(ComptimeError::IntegerOverflow { op: "<<", span })?;
            a.checked_shl(shift)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: "<<", span })
        }
        BinaryOp::Shr => {
            let a = lhs.as_int(span)?;
            let b = rhs.as_int(span)?;
            let shift = u32::try_from(b)
                .ok()
                .filter(|&s| s < 128)
                .ok_or(ComptimeError::IntegerOverflow { op: ">>", span })?;
            a.checked_shr(shift)
                .map(ComptimeValue::Int)
                .ok_or(ComptimeError::IntegerOverflow { op: ">>", span })
        }
        BinaryOp::Eq => Ok(ComptimeValue::Bool(eval_eq(&lhs, &rhs, span)?)),
        BinaryOp::Ne => Ok(ComptimeValue::Bool(!eval_eq(&lhs, &rhs, span)?)),
        BinaryOp::Lt => Ok(ComptimeValue::Bool(lhs.as_int(span)? < rhs.as_int(span)?)),
        BinaryOp::Le => Ok(ComptimeValue::Bool(lhs.as_int(span)? <= rhs.as_int(span)?)),
        BinaryOp::Gt => Ok(ComptimeValue::Bool(lhs.as_int(span)? > rhs.as_int(span)?)),
        BinaryOp::Ge => Ok(ComptimeValue::Bool(lhs.as_int(span)? >= rhs.as_int(span)?)),
        BinaryOp::And => Ok(ComptimeValue::Bool(
            lhs.as_bool(span)? && rhs.as_bool(span)?,
        )),
        BinaryOp::Or => Ok(ComptimeValue::Bool(
            lhs.as_bool(span)? || rhs.as_bool(span)?,
        )),
    }
}

fn eval_eq(lhs: &ComptimeValue, rhs: &ComptimeValue, span: Span) -> Result<bool, ComptimeError> {
    match (lhs, rhs) {
        (ComptimeValue::Int(a), ComptimeValue::Int(b)) => Ok(a == b),
        (ComptimeValue::Bool(a), ComptimeValue::Bool(b)) => Ok(a == b),
        (ComptimeValue::Str(a), ComptimeValue::Str(b)) => Ok(a == b),
        (ComptimeValue::Char(a), ComptimeValue::Char(b)) => Ok(a == b),
        (ComptimeValue::Unit, ComptimeValue::Unit) => Ok(true),
        (a, b) => Err(ComptimeError::TypeMismatch {
            expected: a.type_name(),
            found: b.type_name().to_string(),
            span,
        }),
    }
}

fn eval_field(
    receiver: ComptimeValue,
    field: &str,
    span: Span,
) -> Result<ComptimeValue, ComptimeError> {
    match receiver {
        ComptimeValue::StructType(meta) => match field {
            "fields" => Ok(ComptimeValue::FieldList(meta.fields)),
            "name" => Ok(ComptimeValue::Str(meta.name)),
            "is_frozen" => Ok(ComptimeValue::Bool(meta.layout == LayoutModifier::Frozen)),
            "field_count" => Ok(ComptimeValue::Int(meta.fields.len() as i128)),
            _ => Err(ComptimeError::UndefinedField {
                target: format!("struct {}", meta.name),
                field: field.to_string(),
                span,
            }),
        },
        ComptimeValue::FieldList(fields) => match field {
            "len" => Ok(ComptimeValue::Int(fields.len() as i128)),
            _ => Err(ComptimeError::UndefinedField {
                target: "FieldList".to_string(),
                field: field.to_string(),
                span,
            }),
        },
        ComptimeValue::FieldMeta(meta) => match field {
            "name" => Ok(ComptimeValue::Str(meta.name)),
            "index" => Ok(ComptimeValue::Int(meta.index as i128)),
            "is_pub" => Ok(ComptimeValue::Bool(meta.is_pub)),
            "ty" => Ok(ComptimeValue::Type(meta.ty)),
            _ => Err(ComptimeError::UndefinedField {
                target: format!("Field({})", meta.name),
                field: field.to_string(),
                span,
            }),
        },
        other => Err(ComptimeError::UndefinedField {
            target: other.type_name().to_string(),
            field: field.to_string(),
            span,
        }),
    }
}

fn is_const_literal(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Literal(
            Literal::Int(_) | Literal::Bool(_) | Literal::Char(_) | Literal::String(_)
        )
    )
}

fn value_to_expr(val: &ComptimeValue, span: Span) -> Option<Expr> {
    match val {
        ComptimeValue::Int(n) if *n >= 0 => Some(Expr::new(
            ExprKind::Literal(Literal::Int(n.to_string())),
            span,
        )),
        ComptimeValue::Int(n) => {
            let abs_str = n.unsigned_abs().to_string();
            Some(Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(Expr::new(ExprKind::Literal(Literal::Int(abs_str)), span)),
                },
                span,
            ))
        }
        ComptimeValue::Bool(b) => Some(Expr::new(ExprKind::Literal(Literal::Bool(*b)), span)),
        ComptimeValue::Str(s) => Some(Expr::new(
            ExprKind::Literal(Literal::String(s.clone())),
            span,
        )),
        ComptimeValue::Char(c) => Some(Expr::new(ExprKind::Literal(Literal::Char(*c)), span)),
        _ => None,
    }
}

fn simplify_single_expr_block(block: Block, span: Span) -> Expr {
    if block.stmts.is_empty()
        && let Some(tail) = block.tail
    {
        return *tail;
    }
    Expr::new(ExprKind::Block(block), span)
}
