//! Structured compile-time evaluation and metaprogramming errors.

use fermix_syntax::{Diagnostic, Span};
use std::fmt;

/// Structured error returned by the `fermix-comptime` evaluator and AST generators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComptimeError {
    /// Execution exceeded the deterministic fuel budget (guards against infinite loops).
    FuelExhausted {
        limit: u64,
        steps_used: u64,
        span: Span,
    },
    /// Call stack exceeded the maximum compile-time recursion depth.
    RecursionLimitExceeded {
        limit: usize,
        fn_name: String,
        span: Span,
    },
    /// Division or remainder by zero during constant folding.
    DivisionByZero { span: Span },
    /// Integer arithmetic overflow or invalid shift amount.
    IntegerOverflow { op: &'static str, span: Span },
    /// Invalid integer literal syntax during evaluation.
    InvalidIntLiteral { raw: String, span: Span },
    /// Type mismatch between operands or expected/actual comptime value.
    TypeMismatch {
        expected: &'static str,
        found: String,
        span: Span,
    },
    /// Undefined identifier, constant, function, or struct name.
    UndefinedSymbol { name: String, span: Span },
    /// Undefined field on a reflected type or struct metadata value.
    UndefinedField {
        target: String,
        field: String,
        span: Span,
    },
    /// Arity mismatch when calling a comptime function or builtin.
    ArityMismatch {
        callee: String,
        expected: usize,
        found: usize,
        span: Span,
    },
    /// Attempted to assign to an immutable `let` binding or non-place expression.
    InvalidAssignment { message: String, span: Span },
    /// Expression or statement is not supported during compile-time evaluation.
    UnsupportedConstruct { construct: &'static str, span: Span },
    /// `SoA` expansion requires a `frozen struct` layout for deterministic ABI/SIMD packing.
    NonFrozenStructForSoa {
        struct_name: String,
        found_layout: &'static str,
        span: Span,
    },
    /// `SoA` expansion requires at least one field in the source struct.
    EmptyStructForSoa { struct_name: String, span: Span },
    /// `SoA` or `Arena` capacity must be greater than zero (and fit in `u32` for Arena).
    InvalidCapacity {
        construct: &'static str,
        cap: usize,
        reason: &'static str,
        span: Span,
    },
    /// Invalid identifier supplied to a compile-time generator.
    InvalidIdentifier { name: String, span: Span },
    /// Explicit `@compile_error(...)` triggered by user comptime code.
    CompileError { message: String, span: Span },
}

impl ComptimeError {
    /// Returns the stable Fermix diagnostic code (`E04xx` range for comptime errors).
    pub const fn code(&self) -> &'static str {
        match self {
            Self::FuelExhausted { .. } => "E0401",
            Self::RecursionLimitExceeded { .. } => "E0402",
            Self::DivisionByZero { .. } => "E0403",
            Self::IntegerOverflow { .. } => "E0404",
            Self::InvalidIntLiteral { .. } => "E0405",
            Self::TypeMismatch { .. } => "E0406",
            Self::UndefinedSymbol { .. } => "E0407",
            Self::UndefinedField { .. } => "E0408",
            Self::ArityMismatch { .. } => "E0409",
            Self::InvalidAssignment { .. } => "E0410",
            Self::UnsupportedConstruct { .. } => "E0411",
            Self::NonFrozenStructForSoa { .. } => "E0412",
            Self::EmptyStructForSoa { .. } => "E0413",
            Self::InvalidCapacity { .. } => "E0414",
            Self::InvalidIdentifier { .. } => "E0415",
            Self::CompileError { .. } => "E0416",
        }
    }

    /// Returns the source span associated with this error.
    pub const fn span(&self) -> Span {
        match self {
            Self::FuelExhausted { span, .. }
            | Self::RecursionLimitExceeded { span, .. }
            | Self::DivisionByZero { span }
            | Self::IntegerOverflow { span, .. }
            | Self::InvalidIntLiteral { span, .. }
            | Self::TypeMismatch { span, .. }
            | Self::UndefinedSymbol { span, .. }
            | Self::UndefinedField { span, .. }
            | Self::ArityMismatch { span, .. }
            | Self::InvalidAssignment { span, .. }
            | Self::UnsupportedConstruct { span, .. }
            | Self::NonFrozenStructForSoa { span, .. }
            | Self::EmptyStructForSoa { span, .. }
            | Self::InvalidCapacity { span, .. }
            | Self::InvalidIdentifier { span, .. }
            | Self::CompileError { span, .. } => *span,
        }
    }

    /// Converts this structured error into a `fermix_syntax::Diagnostic`.
    pub fn to_diagnostic(&self) -> Diagnostic {
        let diag = Diagnostic::error(self.code(), self.to_string(), self.span());
        match self {
            Self::FuelExhausted { limit, .. } => diag.with_help(format!(
                "check for infinite loops in comptime code or raise fuel_limit above {limit}"
            )),
            Self::NonFrozenStructForSoa { struct_name, .. } => diag.with_help(format!(
                "declare `frozen struct {struct_name} {{ ... }}` to lock field order for SoA vectorization"
            )),
            _ => diag,
        }
    }
}

impl fmt::Display for ComptimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FuelExhausted {
                limit, steps_used, ..
            } => write!(
                f,
                "comptime fuel limit exhausted: executed {steps_used} steps (limit: {limit})"
            ),
            Self::RecursionLimitExceeded { limit, fn_name, .. } => write!(
                f,
                "comptime recursion depth limit ({limit}) exceeded while calling `{fn_name}`"
            ),
            Self::DivisionByZero { .. } => write!(f, "division or remainder by zero in comptime"),
            Self::IntegerOverflow { op, .. } => {
                write!(f, "integer overflow in comptime `{op}` operation")
            }
            Self::InvalidIntLiteral { raw, .. } => {
                write!(f, "invalid integer literal `{raw}` in comptime")
            }
            Self::TypeMismatch {
                expected, found, ..
            } => write!(
                f,
                "comptime type mismatch: expected {expected}, found {found}"
            ),
            Self::UndefinedSymbol { name, .. } => {
                write!(f, "undefined comptime symbol `{name}`")
            }
            Self::UndefinedField { target, field, .. } => {
                write!(f, "no field `{field}` on comptime value `{target}`")
            }
            Self::ArityMismatch {
                callee,
                expected,
                found,
                ..
            } => write!(
                f,
                "comptime call to `{callee}` expected {expected} argument(s), found {found}"
            ),
            Self::InvalidAssignment { message, .. } => {
                write!(f, "invalid comptime assignment: {message}")
            }
            Self::UnsupportedConstruct { construct, .. } => {
                write!(
                    f,
                    "unsupported construct in comptime evaluation: {construct}"
                )
            }
            Self::NonFrozenStructForSoa {
                struct_name,
                found_layout,
                ..
            } => write!(
                f,
                "SoA expansion requires a `frozen struct`, but `{struct_name}` has `{found_layout}` layout"
            ),
            Self::EmptyStructForSoa { struct_name, .. } => write!(
                f,
                "cannot expand `SoA` for struct `{struct_name}` with zero fields"
            ),
            Self::InvalidCapacity {
                construct,
                cap,
                reason,
                ..
            } => write!(f, "invalid capacity {cap} for `{construct}`: {reason}"),
            Self::InvalidIdentifier { name, .. } => {
                write!(f, "invalid Fermix identifier `{name}`")
            }
            Self::CompileError { message, .. } => write!(f, "compile error: {message}"),
        }
    }
}

impl std::error::Error for ComptimeError {}
