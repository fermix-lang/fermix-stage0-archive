//! Fermix M1 Native Code Generation Backend.
//!
//! Defines a clean, backend-agnostic [`Backend`] trait and minimal low-level MIR
//! ([`mir`]), together with a zero-external-dependency, offline-reliable strict C23
//! backend lowerer ([`C23Backend`]) that compiles Fermix MIR modules into native
//! executables and `.so` shared libraries via the system C compiler (`cc`/`gcc`).

pub mod backend;
pub mod c23;
pub mod mir;

pub use backend::{
    ArtifactKind, Backend, CStandard, CodegenOptions, CodegenProfile, CompileOptions,
    CompiledArtifact, EmittedUnit,
};
pub use c23::{C23Backend, C23Error};
pub use mir::{
    ArithIntrinsicOp, BasicBlock, BinOp, CallTarget, ConstValue, ExternFunctionDecl,
    ExternResilientDecl, Linkage, MirEnumDef, MirEnumVariant, MirExternFn, MirFn, MirFunction,
    MirInterfaceDef, MirInterfaceMethod, MirLocal, MirModule, MirParam, MirType, MirWitnessTable,
    Operand, ResilientStructMir, Rvalue, Statement, Terminator, UnaryOp,
};
