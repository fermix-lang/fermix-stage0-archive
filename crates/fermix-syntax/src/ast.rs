//! Complete Abstract Syntax Tree (AST) definitions for Fermix v0.1.

use crate::span::Span;

/// Identifier with exact source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

impl Ident {
    pub fn new(name: impl Into<String>, span: Span) -> Self {
        Self {
            name: name.into(),
            span,
        }
    }
}

/// String literal value with span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringLit {
    pub value: String,
    pub span: Span,
}

/// Root AST node for a single `.fmx` source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleFile {
    pub module_decl: Option<ModuleDecl>,
    pub imports: Vec<ImportDecl>,
    pub items: Vec<Item>,
    pub span: Span,
}

/// Module header declaration: `[export] module a.b.c [abi("1.0")];`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDecl {
    pub is_export: bool,
    pub path: Vec<Ident>,
    pub abi: Option<StringLit>,
    pub span: Span,
}

/// Import declaration: `import a.b;`, `import a.b.{X, Y as Z};`, or `import "rel/path.fmx";`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDecl {
    pub path: Vec<Ident>,
    pub file_path: Option<StringLit>,
    pub items: Option<Vec<ImportItem>>,
    pub span: Span,
}

/// Single entry inside an import group `{ Name [as Alias] }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    pub name: Ident,
    pub alias: Option<Ident>,
    pub span: Span,
}

/// Attribute annotation: `@align(64)`, `@repr(C)`, `@packed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub name: Ident,
    pub args: Vec<Expr>,
    pub span: Span,
}

/// Item visibility and optional ABI export marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visibility {
    Private,
    Pub(Span),
    Export { abi: Option<StringLit>, span: Span },
}

/// Top-level or nested item with attributes and visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub attrs: Vec<Attribute>,
    pub vis: Visibility,
    pub kind: ItemKind,
    pub span: Span,
}

impl Item {
    /// Returns the foreign ABI string (e.g. `"C"`) if this item was declared with `extern "<abi>"`.
    pub fn extern_abi(&self) -> Option<&str> {
        for attr in &self.attrs {
            if attr.name.name == "extern"
                && let Some(Expr {
                    kind: ExprKind::Literal(Literal::String(abi)),
                    ..
                }) = attr.args.first()
            {
                return Some(abi.as_str());
            }
        }
        None
    }

    /// Returns `true` if this item was declared with `extern "C"`.
    pub fn is_extern_c(&self) -> bool {
        self.extern_abi() == Some("C")
    }

    /// Returns the export ABI string (e.g. `"C"` or `"1.0"`) if declared with `export "<abi>"` or `export abi("<abi>")`.
    pub fn export_abi(&self) -> Option<&str> {
        match &self.vis {
            Visibility::Export { abi: Some(lit), .. } => Some(lit.value.as_str()),
            _ => None,
        }
    }

    /// Returns `true` if this item is exported with unmangled C ABI (`export "C"`).
    pub fn is_export_c(&self) -> bool {
        self.export_abi() == Some("C")
    }

    /// Returns `true` if this item carries the `@must_use` attribute.
    pub fn is_must_use(&self) -> bool {
        self.attrs.iter().any(|attr| attr.name.name == "must_use")
    }
}

/// Concrete top-level item kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    Fn(FnDecl),
    Subscript(SubscriptDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Interface(InterfaceDecl),
    Impl(ImplDecl),
    TypeAlias(TypeAliasDecl),
    Const(ConstDecl),
    ComptimeBlock(Block),
}

/// Non-escaping borrowed projection (`subscript name(...) -> [inout] T { yield ...; }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptDecl {
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub yield_mode: ParamMode,
    pub yield_type: TypeExpr,
    pub using_clause: Vec<CapabilityParam>,
    pub where_clause: Vec<WherePredicate>,
    pub body: Option<Block>,
    pub span: Span,
}

/// Function or method declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnDecl {
    pub is_comptime: bool,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret_type: Option<TypeExpr>,
    pub error_type: Option<TypeExpr>,
    pub using_clause: Vec<CapabilityParam>,
    pub where_clause: Vec<WherePredicate>,
    pub body: Option<Block>,
    pub span: Span,
}

/// Generic parameter in `[T, comptime N: usize]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericParam {
    pub is_comptime: bool,
    pub name: Ident,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

/// Value-semantics parameter passing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamMode {
    /// Default read-only borrow (`let x: T` or `x: T`).
    Let,
    /// Exclusive non-escaping mutable borrow (`inout x: T`).
    Inout,
    /// Ownership transfer (`sink x: T`).
    Sink,
    /// Compile-time parameter (`comptime N: usize`).
    Comptime,
}

/// Function parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub mode: ParamMode,
    pub name: Ident,
    pub ty: TypeExpr,
    pub span: Span,
}

/// Capability entry inside `using(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityParam {
    pub mode: ParamMode,
    pub name: Option<Ident>,
    pub ty: TypeExpr,
    pub span: Span,
}

/// Predicate inside a `where` clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WherePredicate {
    TypeBound {
        target: TypePath,
        bounds: Vec<TypePath>,
        span: Span,
    },
    Requires {
        expr: Expr,
        span: Span,
    },
    StaticRequires {
        expr: Expr,
        span: Span,
    },
    Ensures {
        expr: Expr,
        span: Span,
    },
    StaticEnsures {
        expr: Expr,
        span: Span,
    },
    Invariant {
        expr: Expr,
        span: Span,
    },
}

/// Memory layout stability modifier for structs and enums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayoutModifier {
    Default,
    Frozen,
    Resilient,
}

/// Struct declaration (`struct`, `frozen struct`, `resilient struct`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDecl {
    pub layout: LayoutModifier,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub where_clause: Vec<WherePredicate>,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

/// Struct or struct-variant field declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDecl {
    pub attrs: Vec<Attribute>,
    pub is_pub: bool,
    pub name: Ident,
    pub ty: TypeExpr,
    pub span: Span,
}

/// Enum declaration (`enum`, `frozen enum`, `resilient enum`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDecl {
    pub layout: LayoutModifier,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub where_clause: Vec<WherePredicate>,
    pub variants: Vec<VariantDecl>,
    pub span: Span,
}

/// Enum variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantDecl {
    pub attrs: Vec<Attribute>,
    pub name: Ident,
    pub payload: VariantPayload,
    pub discriminant: Option<Expr>,
    pub span: Span,
}

/// Payload shape of an enum variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VariantPayload {
    Unit,
    Tuple(Vec<TypeExpr>),
    Struct(Vec<FieldDecl>),
}

/// Interface declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceDecl {
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub super_interfaces: Vec<TypePath>,
    pub where_clause: Vec<WherePredicate>,
    pub items: Vec<Item>,
    pub span: Span,
}

/// Inherent or interface implementation block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplDecl {
    pub generics: Vec<GenericParam>,
    pub interface: Option<TypeExpr>,
    pub target: TypeExpr,
    pub where_clause: Vec<WherePredicate>,
    pub items: Vec<Item>,
    pub span: Span,
}

/// Type alias or associated type declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeAliasDecl {
    pub is_comptime: bool,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

/// Constant declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstDecl {
    pub is_comptime: bool,
    pub name: Ident,
    pub ty: TypeExpr,
    pub value: Expr,
    pub span: Span,
}

/// Type expression with span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeExpr {
    pub kind: TypeKind,
    pub span: Span,
}

impl TypeExpr {
    pub fn new(kind: TypeKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Qualified type path with optional generic arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypePath {
    pub segments: Vec<Ident>,
    pub args: Vec<TypeArg>,
    pub span: Span,
}

/// Generic argument inside `[...]` in type or turbofish position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeArg {
    Type(TypeExpr),
    ConstExpr(Expr),
}

/// Parameter inside a function type `fn(inout T, U) -> R ! E`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnTypeParam {
    pub mode: ParamMode,
    pub ty: TypeExpr,
    pub span: Span,
}

/// Type expression variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeKind {
    Path(TypePath),
    Array {
        elem: Box<TypeExpr>,
        len: Box<Expr>,
    },
    Slice {
        elem: Box<TypeExpr>,
    },
    Tuple(Vec<TypeExpr>),
    RawPtr {
        is_mut: bool,
        target: Box<TypeExpr>,
    },
    Fn {
        params: Vec<FnTypeParam>,
        ret_type: Option<Box<TypeExpr>>,
        error_type: Option<Box<TypeExpr>>,
        using_clause: Vec<CapabilityParam>,
    },
    Unit,
    Error,
}

/// Block expression `{ stmt* tail_expr? }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

/// Statement inside a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

impl Stmt {
    pub fn new(kind: StmtKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Concrete statement kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StmtKind {
    Let {
        pattern: Pattern,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    Var {
        name: Ident,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    Defer {
        body: Expr,
    },
    Item(Box<Item>),
    Expr {
        expr: Expr,
        has_semi: bool,
    },
    Empty,
}

/// Expression node with span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Literal value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    Int(String),
    Float(String),
    Char(char),
    String(String),
    Bool(bool),
}

/// Prefix unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
    Deref,
}

/// Binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

/// Assignment operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
}

/// Call-site argument passing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArgMode {
    Default,
    Inout,
    Sink,
}

/// Argument passed to a function, method, or built-in intrinsic call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArg {
    pub mode: ArgMode,
    pub expr: Expr,
    pub span: Span,
}

/// Field initializer in a struct literal `Foo { x: 1, y }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInit {
    pub name: Ident,
    pub value: Option<Expr>,
    pub span: Span,
}

/// Capability binding inside `with(inout ring = r, alloc = a) { ... }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithBinding {
    pub is_inout: bool,
    pub name: Ident,
    pub value: Expr,
    pub span: Span,
}

/// Single arm in a `match` expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

/// Concrete expression kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    Literal(Literal),
    Path {
        segments: Vec<Ident>,
        type_args: Vec<TypeArg>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        ty: TypeExpr,
    },
    Range {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    Field {
        receiver: Box<Expr>,
        field: Ident,
    },
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: Ident,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    BuiltinCall {
        name: Ident,
        type_args: Vec<TypeArg>,
        args: Vec<CallArg>,
    },
    StructLit {
        path: Vec<Ident>,
        type_args: Vec<TypeArg>,
        fields: Vec<FieldInit>,
    },
    ArrayLit(Vec<Expr>),
    ArrayRepeat {
        value: Box<Expr>,
        count: Box<Expr>,
    },
    TupleLit(Vec<Expr>),
    Block(Block),
    If {
        is_comptime: bool,
        cond: Box<Expr>,
        then_branch: Block,
        else_branch: Option<Box<Expr>>,
    },
    While {
        cond: Box<Expr>,
        body: Block,
    },
    For {
        is_comptime: bool,
        binding: Pattern,
        iter: Box<Expr>,
        body: Block,
    },
    Loop {
        max_iters: Option<Box<Expr>>,
        body: Block,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    With {
        bindings: Vec<WithBinding>,
        body: Block,
    },
    Comptime {
        body: Block,
    },
    Raw {
        /// Fine-grained raw capabilities (e.g. `raw(Mem, Asm) { ... }`).
        /// Empty denotes a bare `raw { ... }` block (rejected by checker with E2006).
        caps: Vec<Ident>,
        body: Block,
    },
    Try {
        expr: Box<Expr>,
    },
    Catch {
        expr: Box<Expr>,
        err_binding: Option<Ident>,
        handler: Box<Expr>,
    },
    Return {
        value: Option<Box<Expr>>,
    },
    Yield {
        is_inout: bool,
        value: Box<Expr>,
    },
    Fail {
        error: Box<Expr>,
    },
    Break {
        value: Option<Box<Expr>>,
    },
    Continue,
    Error,
}

/// Pattern node used in `let`, `for`, and `match`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

impl Pattern {
    pub fn new(kind: PatternKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Field entry inside a struct pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatField {
    pub name: Ident,
    pub pattern: Option<Pattern>,
    pub span: Span,
}

/// Concrete pattern kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternKind {
    Wildcard,
    Ident(Ident),
    Literal(Literal),
    Range {
        start: Literal,
        end: Literal,
        inclusive: bool,
    },
    Tuple(Vec<Pattern>),
    Variant {
        path: Vec<Ident>,
        args: Vec<Pattern>,
    },
    Struct {
        path: Vec<Ident>,
        fields: Vec<PatField>,
        has_rest: bool,
    },
    Or(Vec<Pattern>),
    Error,
}
