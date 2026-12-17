//! `fermix-check`: Standalone static type, ownership, capability, uninitialized-buffer,
//! and `where` contract checker for Fermix.
//!
//! Zero external crate dependencies; designed to accept clean HIR lowered from `fermix-syntax`.

#![forbid(unsafe_code)]

pub mod checker;
pub mod diag;
pub mod generics;
pub mod hir;
pub mod interval;
pub mod span;

pub use checker::{
    check_extended_module, check_extended_module_v02, check_module, check_module_with_items,
};
pub use diag::{
    CheckReport, ContractRecord, ContractVerdict, Diagnostic, DiagnosticCode, RelatedSpan, Severity,
};
pub use generics::{
    GenericCheckInput, GenericFnSpec, GenericInstantiationSite, GenericMethodCallSite,
    check_generic_definitions,
};
pub use hir::{
    Arg, ArgMode, ArithIntrinsicKind, BinOp, BitfieldFieldSpec, BitfieldIntrinsicKind,
    BitfieldStructSpec, Capability, CmpOp, ContractTerm, EnumDef, EnumVariantDef, Expr,
    ExtendedModule, FieldDef, FnAbi, FnDef, ImplDef, InterfaceDef, InterfaceMethodSig, Literal,
    MatchArm, MatchPattern, MmioAccess, MmioIntrinsicKind, MmioRegSpec, Module, Param, ParamMode,
    Place, Predicate, Stmt, StructDef, SubscriptDef, Type, UnOp, V02ModuleMeta, WhereClause,
};
pub use interval::{AbstractEnv, Interval};
pub use span::Span;
