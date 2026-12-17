//! Clean, standalone High-Level Intermediate Representation (HIR) for `fermix-check`.
//!
//! Designed to be lowered directly from `fermix-syntax` AST without coupling
//! `fermix-check` to parser internals.

use crate::span::Span;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A complete Fermix module to be statically checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    pub structs: Vec<StructDef>,
    pub functions: Vec<FnDef>,
}

/// Struct definition. Bare references are forbidden in fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDef {
    pub name: String,
    pub is_resilient: bool,
    pub fields: Vec<FieldDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    pub ty: Type,
    pub span: Span,
}

/// A single variant of a tagged `enum` with optional tuple payload types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumVariantDef {
    pub name: String,
    pub payload: Vec<Type>,
    pub span: Span,
}

/// Tagged `enum` definition checked for exhaustive `match` coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<EnumVariantDef>,
    pub span: Span,
}

/// Required method signature inside an `interface` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceMethodSig {
    pub name: String,
    pub params: Vec<Param>,
    pub ret_ty: Type,
    pub span: Span,
}

/// Interface definition declaring required methods for witness dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceDef {
    pub name: String,
    pub methods: Vec<InterfaceMethodSig>,
    pub span: Span,
}

/// Concrete implementation of an `interface` for a target struct or enum type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplDef {
    pub interface_name: String,
    pub target_type: String,
    pub methods: Vec<FnDef>,
    pub span: Span,
}

/// Non-escaping borrowed projection (`subscript name(...) -> [inout] T { yield ...; }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptDef {
    pub name: String,
    pub params: Vec<Param>,
    pub yield_mode: ParamMode,
    pub yield_ty: Type,
    pub using: Vec<Capability>,
    pub where_clauses: Vec<WhereClause>,
    pub body: Option<Vec<Stmt>>,
    pub span: Span,
}

/// Access mode for typed hardware MMIO registers (`#43` P3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmioAccess {
    /// Read-only register (`RO`): reads allowed, writes statically rejected (`E1008`).
    Ro,
    /// Write-only register (`WO`): writes allowed, reads statically rejected (`E1008`).
    Wo,
    /// Read-write register (`RW`): both reads and writes allowed.
    Rw,
}

impl MmioAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ro => "RO",
            Self::Wo => "WO",
            Self::Rw => "RW",
        }
    }
}

/// Top-level `@mmio(addr, RO | WO | RW) const NAME: T = ...;` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MmioRegSpec {
    pub name: String,
    pub addr: u64,
    pub access: MmioAccess,
    pub access_valid: bool,
    pub val_ty: Type,
    pub span: Span,
}

/// Bit-range specification `@bits(offset, width)` on a `@bitfield(T)` / `@packed` struct field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitfieldFieldSpec {
    pub field_name: String,
    pub offset: i64,
    pub width: i64,
    pub span: Span,
}

/// Bitfield struct specification (`@bitfield(T)` or `@packed` with `@bits(...)` fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitfieldStructSpec {
    pub struct_name: String,
    pub backing_ty: Type,
    pub fields: Vec<BitfieldFieldSpec>,
    pub span: Span,
}

/// Optional v0.2 static metadata attached to an [`ExtendedModule`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V02ModuleMeta {
    /// Non-escaping `subscript` projections defined in this module.
    pub subscripts: Vec<SubscriptDef>,
    /// Functions annotated with `@must_use`.
    pub must_use_fns: BTreeSet<String>,
    /// Struct or enum types annotated with `@must_use`.
    pub must_use_types: BTreeSet<String>,
    /// `(fn_name, clause_index)` pairs declared as `where static requires` / `static ensures`.
    pub static_contract_clauses: BTreeSet<(String, usize)>,
    /// Functions originating from trusted `std.*` modules that may encapsulate `raw(FFI)`
    /// and `extern "C"` calls without exposing `using(FFI)` in their public signatures.
    pub trusted_std_fns: BTreeSet<String>,
    /// Types originating from trusted `std.*` modules whose `impl Drop` methods may
    /// encapsulate `raw(FFI)` and `extern "C"` cleanup without exposing `using(FFI)`.
    pub trusted_std_types: BTreeSet<String>,
    /// Functions annotated with `@no_recursion` (`#43` P3.3).
    pub no_recursion_fns: BTreeSet<String>,
    /// Bitfield structs (`@bitfield(T)` / `@packed` + `@bits(off, w)`, `#43` P3.2).
    pub bitfield_structs: BTreeMap<String, BitfieldStructSpec>,
    /// Top-level `@mmio(addr, RO | WO | RW)` hardware register declarations (`#43` P3.2).
    pub mmio_regs: BTreeMap<String, MmioRegSpec>,
}

/// Extended module container combining the core [`Module`] with enums, interfaces, and impls
/// while preserving 100% backward compatibility with `Module { name, structs, functions }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendedModule {
    pub module: Module,
    pub enums: Vec<EnumDef>,
    pub interfaces: Vec<InterfaceDef>,
    pub impls: Vec<ImplDef>,
}

/// Pattern matched in an `Expr::Match` arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchPattern {
    /// Catch-all wildcard `_`.
    Wildcard,
    /// Enum variant pattern `Enum.Variant(b0, b1, ...)` or `Variant(b0, ...)`.
    Variant {
        enum_name: Option<String>,
        variant: String,
        bindings: Vec<String>,
    },
    /// Literal pattern (e.g., `true`, `false`, `0`).
    Literal(Literal),
}

/// Single arm of an `Expr::Match` expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub body: Expr,
    pub span: Span,
}

/// Parameter passing convention under Fermix's mutable value semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamMode {
    /// Immutable projection / value read (`let`).
    Let,
    /// Exclusive local mutable borrow (`inout`). Cannot escape or alias.
    Inout,
    /// Consuming ownership transfer (`sink`). Invalidates caller binding.
    Sink,
}

impl ParamMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ParamMode::Let => "let",
            ParamMode::Inout => "inout",
            ParamMode::Sink => "sink",
        }
    }
}

/// Explicit capability required by a function via `using`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Capability {
    Alloc,
    Io,
    Ffi,
    Mem,
    Asm,
    Spawn,
    Custom(String),
}

impl Capability {
    pub fn as_str(&self) -> &str {
        match self {
            Capability::Alloc => "alloc",
            Capability::Io => "io",
            Capability::Ffi => "FFI",
            Capability::Mem => "Mem",
            Capability::Asm => "Asm",
            Capability::Spawn => "Spawn",
            Capability::Custom(name) => name.as_str(),
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Core Fermix types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Unit,
    Bool,
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
    F32,
    F64,
    Str,
    Never,
    Struct(String),
    Enum(String),
    Interface(String),
    Slice(Box<Type>),
    /// Fixed-length array `[elem; len]`.
    Array {
        elem: Box<Type>,
        len: usize,
    },
    /// Uninitialized buffer with element type and optional statically known length.
    UninitBuf {
        elem: Box<Type>,
        len: Option<usize>,
    },
    /// Fallible result type `ok ! err`.
    Fallible {
        ok: Box<Type>,
        err: Box<Type>,
    },
    /// Bare reference type (used to catch forbidden storage in structs or escapes).
    BorrowedRef {
        mutable: bool,
        inner: Box<Type>,
    },
    /// Raw pointer type (`*T` or `*var T`). Allowed in structs but non-`Send` (ADR-12).
    RawPtr {
        mutable: bool,
        inner: Box<Type>,
    },
    /// Strongly typed function pointer `fn(mode T, ...) -> R`.
    FnPtr {
        params: Vec<(ParamMode, Type)>,
        ret_ty: Box<Type>,
    },
}

impl Type {
    /// Returns true if this type is an integer type eligible for interval reasoning.
    pub fn is_int(&self) -> bool {
        matches!(
            self,
            Type::I8
                | Type::I16
                | Type::I32
                | Type::I64
                | Type::Isize
                | Type::U8
                | Type::U16
                | Type::U32
                | Type::U64
                | Type::Usize
        )
    }

    /// Returns true if this type is a floating-point type.
    pub fn is_float(&self) -> bool {
        matches!(self, Type::F32 | Type::F64)
    }

    /// Returns true if this type is a primitive scalar type valid for `as` casts.
    pub fn is_primitive_scalar(&self) -> bool {
        matches!(
            self,
            Type::Bool
                | Type::I8
                | Type::I16
                | Type::I32
                | Type::I64
                | Type::Isize
                | Type::U8
                | Type::U16
                | Type::U32
                | Type::U64
                | Type::Usize
                | Type::F32
                | Type::F64
        )
    }

    /// Returns true if values of this type are trivially copyable (no move invalidation on `let`).
    pub fn is_copy(&self) -> bool {
        matches!(
            self,
            Type::Unit
                | Type::Bool
                | Type::I8
                | Type::I16
                | Type::I32
                | Type::I64
                | Type::Isize
                | Type::U8
                | Type::U16
                | Type::U32
                | Type::U64
                | Type::Usize
                | Type::F32
                | Type::F64
                | Type::Never
                | Type::RawPtr { .. }
                | Type::FnPtr { .. }
        )
    }

    /// Returns true if this type contains a bare reference anywhere inside it.
    pub fn contains_bare_ref(&self) -> bool {
        match self {
            Type::BorrowedRef { .. } => true,
            Type::Slice(inner) => inner.contains_bare_ref(),
            Type::Array { elem, .. } => elem.contains_bare_ref(),
            Type::UninitBuf { elem, .. } => elem.contains_bare_ref(),
            Type::Fallible { ok, err } => ok.contains_bare_ref() || err.contains_bare_ref(),
            Type::FnPtr { params, ret_ty } => {
                params.iter().any(|(_, t)| t.contains_bare_ref()) || ret_ty.contains_bare_ref()
            }
            _ => false,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Unit => write!(f, "()"),
            Type::Bool => write!(f, "bool"),
            Type::I8 => write!(f, "i8"),
            Type::I16 => write!(f, "i16"),
            Type::I32 => write!(f, "i32"),
            Type::I64 => write!(f, "i64"),
            Type::Isize => write!(f, "isize"),
            Type::U8 => write!(f, "u8"),
            Type::U16 => write!(f, "u16"),
            Type::U32 => write!(f, "u32"),
            Type::U64 => write!(f, "u64"),
            Type::Usize => write!(f, "usize"),
            Type::F32 => write!(f, "f32"),
            Type::F64 => write!(f, "f64"),
            Type::Str => write!(f, "str"),
            Type::Never => write!(f, "!"),
            Type::Struct(name) | Type::Enum(name) => write!(f, "{name}"),
            Type::Interface(name) => write!(f, "dyn {name}"),
            Type::Slice(inner) => write!(f, "[{inner}]"),
            Type::Array { elem, len } => write!(f, "[{elem}; {len}]"),
            Type::UninitBuf { elem, len } => match len {
                Some(n) => write!(f, "UninitBuf<{elem}, {n}>"),
                None => write!(f, "UninitBuf<{elem}>"),
            },
            Type::Fallible { ok, err } => write!(f, "{ok} ! {err}"),
            Type::BorrowedRef { mutable, inner } => {
                if *mutable {
                    write!(f, "&inout {inner}")
                } else {
                    write!(f, "&{inner}")
                }
            }
            Type::RawPtr { mutable, inner } => {
                if *mutable {
                    write!(f, "*var {inner}")
                } else {
                    write!(f, "*{inner}")
                }
            }
            Type::FnPtr { params, ret_ty } => {
                write!(f, "fn(")?;
                for (i, (mode, ty)) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{} {ty}", mode.as_str())?;
                }
                write!(f, ") -> {ret_ty}")
            }
        }
    }
}

/// Function parameter definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub mode: ParamMode,
    pub ty: Type,
    pub span: Span,
}

/// Calling convention / FFI ABI linkage of a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FnAbi {
    /// Standard Fermix function.
    #[default]
    Fermix,
    /// Foreign C ABI function declaration (`extern "C" fn ...;`).
    ExternC,
    /// Exported unmangled C ABI function (`export "C" fn ... { ... }`).
    ExportC,
}

/// Function definition with explicit `using` capabilities and `where` contracts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnDef {
    pub name: String,
    pub abi: FnAbi,
    pub params: Vec<Param>,
    pub ret_ty: Type,
    pub using: Vec<Capability>,
    pub where_clauses: Vec<WhereClause>,
    /// `None` denotes an extern/declaration-only function signature.
    pub body: Option<Vec<Stmt>>,
    pub span: Span,
}

/// A `where` contract clause attached to a function or explicit check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhereClause {
    pub predicate: Predicate,
    pub span: Span,
}

/// Comparison operator for `where` predicates and branch refinement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn as_str(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }

    pub fn negate(self) -> Self {
        match self {
            CmpOp::Eq => CmpOp::Ne,
            CmpOp::Ne => CmpOp::Eq,
            CmpOp::Lt => CmpOp::Ge,
            CmpOp::Le => CmpOp::Gt,
            CmpOp::Gt => CmpOp::Le,
            CmpOp::Ge => CmpOp::Lt,
        }
    }

    pub fn flip(self) -> Self {
        match self {
            CmpOp::Eq => CmpOp::Eq,
            CmpOp::Ne => CmpOp::Ne,
            CmpOp::Lt => CmpOp::Gt,
            CmpOp::Le => CmpOp::Ge,
            CmpOp::Gt => CmpOp::Lt,
            CmpOp::Ge => CmpOp::Le,
        }
    }
}

/// Atomic integer term inside a `where` predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractTerm {
    Var(String),
    Int(i128),
    /// Length of a buffer or slice variable (e.g. `buf.len`).
    Len(String),
    Add(Box<ContractTerm>, Box<ContractTerm>),
    Sub(Box<ContractTerm>, Box<ContractTerm>),
}

impl fmt::Display for ContractTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContractTerm::Var(v) => write!(f, "{v}"),
            ContractTerm::Int(n) => write!(f, "{n}"),
            ContractTerm::Len(v) => write!(f, "{v}.len"),
            ContractTerm::Add(a, b) => write!(f, "({a} + {b})"),
            ContractTerm::Sub(a, b) => write!(f, "({a} - {b})"),
        }
    }
}

/// Logical predicate used in `where` contracts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Predicate {
    Cmp {
        op: CmpOp,
        lhs: ContractTerm,
        rhs: ContractTerm,
    },
    And(Box<Predicate>, Box<Predicate>),
    Or(Box<Predicate>, Box<Predicate>),
}

impl fmt::Display for Predicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Predicate::Cmp { op, lhs, rhs } => write!(f, "{lhs} {} {rhs}", op.as_str()),
            Predicate::And(a, b) => write!(f, "({a} && {b})"),
            Predicate::Or(a, b) => write!(f, "({a} || {b})"),
        }
    }
}

/// A place expression (root variable plus optional field projections).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub root: String,
    pub fields: Vec<String>,
    pub span: Span,
}

impl Place {
    pub fn var(name: impl Into<String>, span: Span) -> Self {
        Self {
            root: name.into(),
            fields: Vec::new(),
            span,
        }
    }

    pub fn field(root: impl Into<String>, field: impl Into<String>, span: Span) -> Self {
        Self {
            root: root.into(),
            fields: vec![field.into()],
            span,
        }
    }

    pub fn display_path(&self) -> String {
        if self.fields.is_empty() {
            self.root.clone()
        } else {
            format!("{}.{}", self.root, self.fields.join("."))
        }
    }

    /// Returns true if two places overlap in memory (same root and one field path is a prefix of the other).
    pub fn overlaps(&self, other: &Place) -> bool {
        if self.root != other.root {
            return false;
        }
        let min_len = self.fields.len().min(other.fields.len());
        self.fields[..min_len] == other.fields[..min_len]
    }
}

/// Argument passing mode at a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgMode {
    Let,
    Inout,
    Sink,
}

impl ArgMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ArgMode::Let => "let",
            ArgMode::Inout => "inout",
            ArgMode::Sink => "sink",
        }
    }
}

/// Call argument with explicit passing mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arg {
    pub mode: ArgMode,
    pub expr: Expr,
    pub span: Span,
}

/// Statements inside a function body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    /// `let [mut] name [: ty] = value;`
    Let {
        name: String,
        mutable: bool,
        ty: Option<Type>,
        value: Expr,
        span: Span,
    },
    /// `place = value;`
    Assign {
        place: Place,
        value: Expr,
        span: Span,
    },
    /// `target[index] = value;`
    IndexAssign {
        target: Expr,
        index: Expr,
        value: Expr,
        span: Span,
    },
    /// Expression evaluated for side effects. Fallible results cannot be silently discarded.
    Expr { expr: Expr, span: Span },
    /// `if cond { then_branch } else { else_branch }`
    If {
        cond: Expr,
        then_branch: Vec<Stmt>,
        else_branch: Vec<Stmt>,
        span: Span,
    },
    /// `return [expr];`
    Return { value: Option<Expr>, span: Span },
    /// `yield [inout] expr;` inside a `subscript` projection.
    Yield {
        is_inout: bool,
        value: Expr,
        span: Span,
    },
    /// `while cond { body }`
    While {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    /// `for var in start..end { body }`
    ForRange {
        var: String,
        start: Expr,
        end: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    /// `loop { body }` or bounded `loop(max = N) { body }` (`#43` P3.3).
    BoundedLoop {
        max_iters: Option<Expr>,
        body: Vec<Stmt>,
        span: Span,
    },
    /// Exit the innermost enclosing loop (`break`).
    Break { span: Span },
    /// Skip to the next iteration of the innermost enclosing loop (`continue`).
    Continue { span: Span },
    /// Capability-scoped `raw(Mem, ...)` block (ADR-09 / ADR-11).
    RawBlock {
        caps: Vec<String>,
        body: Vec<Stmt>,
        span: Span,
    },
    /// Scoped structured concurrency block (`parallel { branch1; ... }`, ADR-12).
    Parallel {
        branches: Vec<Vec<Stmt>>,
        span: Span,
    },
    /// Explicit inline `where` contract check / assertion.
    WhereCheck { clause: WhereClause },
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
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

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

/// Literal values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Literal {
    Unit,
    Bool(bool),
    I32(i32),
    I64(i64),
    Usize(usize),
    /// IEEE-754 bit pattern for `f32` (preserves `PartialEq, Eq`).
    F32(u32),
    /// IEEE-754 bit pattern for `f64` (preserves `PartialEq, Eq`).
    F64(u64),
    Str(String),
}

impl Literal {
    /// Constructs an `f32` literal from its IEEE-754 bit representation.
    pub fn f32(value: f32) -> Self {
        Self::F32(value.to_bits())
    }

    /// Constructs an `f64` literal from its IEEE-754 bit representation.
    pub fn f64(value: f64) -> Self {
        Self::F64(value.to_bits())
    }
}

/// Expressions in Fermix HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Lit {
        lit: Literal,
        span: Span,
    },
    Place(Place),
    /// Explicit consuming move (`sink x`).
    Sink {
        place: Place,
        span: Span,
    },
    /// Explicit `inout` borrow expression (used to test/detect illegal escapes such as returning or storing `&inout x`).
    BorrowInout {
        place: Place,
        span: Span,
    },
    /// Struct construction: `StructName { field: expr, ... }`.
    StructInit {
        struct_name: String,
        fields: Vec<(String, Expr)>,
        span: Span,
    },
    /// Function call: `callee(arg1, arg2, ...)`.
    Call {
        callee: String,
        args: Vec<Arg>,
        span: Span,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
        span: Span,
    },
    Unary {
        op: UnOp,
        operand: Box<Expr>,
        span: Span,
    },
    /// Propagate error from a `T ! E` expression (`try expr`).
    Try {
        expr: Box<Expr>,
        span: Span,
    },
    /// Handle error from a `T ! E` expression (`catch expr { err => fallback }`).
    Catch {
        expr: Box<Expr>,
        err_binding: String,
        fallback: Box<Expr>,
        span: Span,
    },
    /// Construct a successful fallible value `ok(expr)` with target error type.
    OkVal {
        expr: Box<Expr>,
        err_ty: Type,
        span: Span,
    },
    /// Construct a failed fallible value `err(expr)` with target ok type.
    ErrVal {
        ok_ty: Type,
        expr: Box<Expr>,
        span: Span,
    },
    /// Allocate an uninitialized buffer `UninitBuf::new::<elem_ty>(len)`.
    UninitBufNew {
        elem_ty: Type,
        len: Option<usize>,
        span: Span,
    },
    /// Write a single element into an `UninitBuf` at `index`.
    BufWrite {
        target: Place,
        index: Box<Expr>,
        value: Box<Expr>,
        span: Span,
    },
    /// Fill all elements of an `UninitBuf`, transitioning it to `Initialized`.
    BufFill {
        target: Place,
        value: Box<Expr>,
        span: Span,
    },
    /// Read an element from an `UninitBuf` at `index` (requires initialized state).
    BufRead {
        target: Place,
        index: Box<Expr>,
        span: Span,
    },
    /// Freeze an initialized `UninitBuf<T>` into a readable `Slice<T>`.
    BufFreeze {
        target: Place,
        span: Span,
    },
    /// Array/slice literal `[e1, e2, ...]`.
    ArrayLit {
        elems: Vec<Expr>,
        span: Span,
    },
    /// Indexing into a slice or buffer `target[index]`.
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
        span: Span,
    },
    /// Length query `target.len` on a slice, buffer, or string.
    SliceLen {
        target: Box<Expr>,
        span: Span,
    },
    /// Construct a tagged enum variant `EnumName.Variant(payload...)`.
    EnumConstruct {
        enum_name: String,
        variant: String,
        payload: Vec<Expr>,
        span: Span,
    },
    /// Exhaustive pattern match `match scrutinee { arms... }`.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
        span: Span,
    },
    /// Block expression `{ stmts...; [tail] }`.
    Block {
        stmts: Vec<Stmt>,
        tail: Option<Box<Expr>>,
        span: Span,
    },
    /// Conditional expression `if cond { then_branch } [else { else_branch }]`.
    If {
        cond: Box<Expr>,
        then_branch: Box<Expr>,
        else_branch: Option<Box<Expr>>,
        span: Span,
    },
    /// Early-exit error return `fail expr`.
    Fail {
        expr: Box<Expr>,
        span: Span,
    },
    /// Explicit primitive cast `expr as ty`.
    Cast {
        expr: Box<Expr>,
        ty: Type,
        span: Span,
    },
    /// Scoped `raw(Cap1, ...)` block expression `{ stmts...; [tail] }`.
    RawBlock {
        caps: Vec<String>,
        stmts: Vec<Stmt>,
        tail: Option<Box<Expr>>,
        span: Span,
    },
    /// Low-level `raw(Mem)` pointer or MMIO intrinsic (E1, E1-bis).
    MemIntrinsic {
        kind: MemIntrinsicKind,
        span: Span,
    },
    /// Explicit three-state arithmetic intrinsic (`@sat_*`, `@wrap_*`, `@checked_*`, #43 P3.1 / #35 E5).
    ArithIntrinsic {
        kind: ArithIntrinsicKind,
        int_ty: Type,
        args: Vec<Expr>,
        out_is_inout: bool,
        span: Span,
    },
    /// Compact bitfield extract/insert intrinsic (`@bf_get` / `@bf_set`, `#43` P3.2).
    BitfieldIntrinsic {
        kind: BitfieldIntrinsicKind,
        int_ty: Type,
        args: Vec<Expr>,
        span: Span,
    },
    /// Typed MMIO register bind/read/write intrinsic (`@mmio` / `@mmio_read` / `@mmio_write`, `#43` P3.2).
    MmioIntrinsic {
        kind: MmioIntrinsicKind,
        span: Span,
    },
}

/// Bitfield extract / insert intrinsics (`#43` P3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitfieldIntrinsicKind {
    /// `@bf_get.[T](raw, offset, width) -> T`
    Get,
    /// `@bf_set.[T](raw, offset, width, val) -> T`
    Set,
}

/// Typed MMIO register bind/read/write intrinsics (`#43` P3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MmioIntrinsicKind {
    /// `@mmio.[T](addr, RO | WO | RW) -> usize` (tracks access mode on the bound local).
    Bind {
        val_ty: Type,
        addr: Box<Expr>,
        access: Option<MmioAccess>,
    },
    /// `@mmio_read(REG)` or `@mmio_read.[T](reg_handle) -> T`
    Read {
        val_ty: Option<Type>,
        reg_name: Option<String>,
        reg_expr: Box<Expr>,
    },
    /// `@mmio_write(REG, val)` or `@mmio_write.[T](reg_handle, val) -> unit`
    Write {
        val_ty: Option<Type>,
        reg_name: Option<String>,
        reg_expr: Box<Expr>,
        value: Box<Expr>,
    },
}

/// Explicit three-state fixed-width integer arithmetic intrinsics (zero signed-overflow UB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithIntrinsicKind {
    /// `@sat_add.[T](a, b) -> T`
    SatAdd,
    /// `@sat_sub.[T](a, b) -> T`
    SatSub,
    /// `@sat_mul.[T](a, b) -> T`
    SatMul,
    /// `@sat_clamp.[T](x, lo, hi) -> T`
    SatClamp,
    /// `@wrap_add.[T](a, b) -> T`
    WrapAdd,
    /// `@wrap_sub.[T](a, b) -> T`
    WrapSub,
    /// `@wrap_mul.[T](a, b) -> T`
    WrapMul,
    /// `@checked_add.[T](a, b, inout out) -> bool`
    CheckedAdd,
    /// `@checked_sub.[T](a, b, inout out) -> bool`
    CheckedSub,
    /// `@checked_mul.[T](a, b, inout out) -> bool`
    CheckedMul,
    /// `@checked_div.[T](a, b, inout out) -> bool`
    CheckedDiv,
}

impl ArithIntrinsicKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::SatAdd => "@sat_add",
            Self::SatSub => "@sat_sub",
            Self::SatMul => "@sat_mul",
            Self::SatClamp => "@sat_clamp",
            Self::WrapAdd => "@wrap_add",
            Self::WrapSub => "@wrap_sub",
            Self::WrapMul => "@wrap_mul",
            Self::CheckedAdd => "@checked_add",
            Self::CheckedSub => "@checked_sub",
            Self::CheckedMul => "@checked_mul",
            Self::CheckedDiv => "@checked_div",
        }
    }

    pub fn expected_arity(self) -> usize {
        match self {
            Self::SatAdd
            | Self::SatSub
            | Self::SatMul
            | Self::WrapAdd
            | Self::WrapSub
            | Self::WrapMul => 2,
            Self::SatClamp
            | Self::CheckedAdd
            | Self::CheckedSub
            | Self::CheckedMul
            | Self::CheckedDiv => 3,
        }
    }

    pub fn is_checked(self) -> bool {
        matches!(
            self,
            Self::CheckedAdd | Self::CheckedSub | Self::CheckedMul | Self::CheckedDiv
        )
    }
}

/// Low-level raw pointer and volatile MMIO intrinsics requiring `raw(Mem)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemIntrinsicKind {
    /// `@ptr_of(x)` -> `*T`
    PtrOf { expr: Box<Expr> },
    /// `@ptr_mut(inout x)` -> `*var T`
    PtrMut { expr: Box<Expr>, is_inout: bool },
    /// `@int_to_ptr.[*T | *var T | T](addr)` -> `*T` or `*var T`
    IntToPtr { target_ty: Type, addr: Box<Expr> },
    /// `@ptr_to_int(ptr)` -> `usize`
    PtrToInt { ptr: Box<Expr> },
    /// `@volatile_read.[T](ptr)` -> `T`
    VolatileRead { val_ty: Type, ptr: Box<Expr> },
    /// `@volatile_write.[T](ptr, value)` -> `unit`
    VolatileWrite {
        val_ty: Type,
        ptr: Box<Expr>,
        value: Box<Expr>,
    },
}

impl Expr {
    pub fn span(&self) -> &Span {
        match self {
            Expr::Lit { span, .. }
            | Expr::Sink { span, .. }
            | Expr::BorrowInout { span, .. }
            | Expr::StructInit { span, .. }
            | Expr::Call { span, .. }
            | Expr::Binary { span, .. }
            | Expr::Unary { span, .. }
            | Expr::Try { span, .. }
            | Expr::Catch { span, .. }
            | Expr::OkVal { span, .. }
            | Expr::ErrVal { span, .. }
            | Expr::UninitBufNew { span, .. }
            | Expr::BufWrite { span, .. }
            | Expr::BufFill { span, .. }
            | Expr::BufRead { span, .. }
            | Expr::BufFreeze { span, .. }
            | Expr::ArrayLit { span, .. }
            | Expr::Index { span, .. }
            | Expr::SliceLen { span, .. }
            | Expr::EnumConstruct { span, .. }
            | Expr::Match { span, .. }
            | Expr::Block { span, .. }
            | Expr::If { span, .. }
            | Expr::Fail { span, .. }
            | Expr::Cast { span, .. }
            | Expr::RawBlock { span, .. }
            | Expr::MemIntrinsic { span, .. }
            | Expr::ArithIntrinsic { span, .. }
            | Expr::BitfieldIntrinsic { span, .. }
            | Expr::MmioIntrinsic { span, .. } => span,
            Expr::Place(p) => &p.span,
        }
    }
}
