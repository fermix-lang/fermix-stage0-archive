//! Dual-track diagnostics (human-readable text + machine-readable JSON).

use crate::hir::Type;
use crate::span::Span;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Severity level of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

/// Stable error and warning codes emitted by `fermix-check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticCode {
    /// Struct field stores a bare reference (violates mutable value semantics).
    E1001StructBareRef,
    /// Use of a value after it was moved via `sink`.
    E1002UseAfterMove,
    /// Simultaneous mutable aliasing (e.g., `swap(inout x, inout x)` or `f(inout x, x)`).
    E1003AliasingViolation,
    /// `inout` reference escapes its local scope (returned or stored).
    E1004InoutEscape,
    /// Unknown identifier (variable, function, struct, or field).
    E1005UndefinedSymbol,
    /// Type mismatch in expression, binding, call, or return.
    E1006TypeMismatch,
    /// Argument count or parameter passing mode (`let`/`inout`/`sink`) mismatch.
    E1007CallSignatureMismatch,
    /// Attempt to mutate or borrow `inout` an immutable binding or non-place expression.
    E1008ImmutableMutation,
    /// Invalid `yield` placement or projection mode mismatch with enclosing `subscript`.
    E1009InvalidYield,
    /// `break` or `continue` used outside of an enclosing `while` or `for` loop.
    E1010InvalidLoopControl,
    /// Missing required capability (`using alloc`, `using io`, etc.).
    E2001MissingCapability,
    /// Unhandled fallible value (`! Err`) discarded without propagation or handling.
    E2002UnhandledError,
    /// Invalid `try` error propagation in a non-fallible or incompatible function.
    E2003InvalidErrorPropagation,
    /// Calling an `extern "C"` function without `using (FFI)` capability.
    E2004MissingFfiCapability,
    /// Discarded `@must_use` return value.
    E2005UnusedMustUse,
    /// Bare unscoped `raw { ... }` or unrecognized raw capability in `raw(...)` (ADR-09 / ADR-11).
    E2006UnscopedRaw,
    /// `raw(Cap)` block used without declaring `using (Cap)` on the enclosing function (ADR-09 / ADR-11).
    E2007MissingRawCapability,
    /// Reading from an uninitialized or partially initialized `UninitBuf`.
    E3001ReadUninitBuf,
    /// Freezing an uninitialized or partially initialized `UninitBuf` into a readable slice.
    E3002FreezeUninitBuf,
    /// Buffer operation applied to a non-buffer value or out-of-bounds index.
    E3003InvalidBufOp,
    /// `where` contract is statically proven to be violated.
    E3004ContractViolated,
    /// `match` expression on an enum (or bool) does not cover all variants.
    E3005NonExhaustiveMatch,
    /// `impl Interface for Type` omits a required method or has a mismatched signature.
    E3006MissingInterfaceMethod,
    /// `where static requires` / `static ensures` could not be statically proven.
    E3007StaticContractUnproven,
    /// Definition-site generic bound violation (unbound interface or missing method on type param).
    E3008GenericBoundViolation,
    /// Passing or returning a `resilient` struct by value across C ABI (`extern "C"` / `export "C"`).
    E4001ResilientAcrossCAbi,
    /// Transferring a non-`Send` value (containing raw pointers or bare references) across a thread boundary (ADR-12).
    E5001NonSendThreadTransfer,
    /// Spawning a thread or parallel task without declaring `using (Spawn)` capability (ADR-12).
    E5002MissingSpawnCapability,
}

impl DiagnosticCode {
    pub fn as_str(self) -> &'static str {
        match self {
            DiagnosticCode::E1001StructBareRef => "E1001",
            DiagnosticCode::E1002UseAfterMove => "E1002",
            DiagnosticCode::E1003AliasingViolation => "E1003",
            DiagnosticCode::E1004InoutEscape => "E1004",
            DiagnosticCode::E1005UndefinedSymbol => "E1005",
            DiagnosticCode::E1006TypeMismatch => "E1006",
            DiagnosticCode::E1007CallSignatureMismatch => "E1007",
            DiagnosticCode::E1008ImmutableMutation => "E1008",
            DiagnosticCode::E1009InvalidYield => "E1009",
            DiagnosticCode::E1010InvalidLoopControl => "E1010",
            DiagnosticCode::E2001MissingCapability => "E2001",
            DiagnosticCode::E2002UnhandledError => "E2002",
            DiagnosticCode::E2003InvalidErrorPropagation => "E2003",
            DiagnosticCode::E2004MissingFfiCapability => "E2004",
            DiagnosticCode::E2005UnusedMustUse => "E2005",
            DiagnosticCode::E2006UnscopedRaw => "E2006",
            DiagnosticCode::E2007MissingRawCapability => "E2007",
            DiagnosticCode::E3001ReadUninitBuf => "E3001",
            DiagnosticCode::E3002FreezeUninitBuf => "E3002",
            DiagnosticCode::E3003InvalidBufOp => "E3003",
            DiagnosticCode::E3004ContractViolated => "E3004",
            DiagnosticCode::E3005NonExhaustiveMatch => "E3005",
            DiagnosticCode::E3006MissingInterfaceMethod => "E3006",
            DiagnosticCode::E3007StaticContractUnproven => "E3007",
            DiagnosticCode::E3008GenericBoundViolation => "E3008",
            DiagnosticCode::E4001ResilientAcrossCAbi => "E4001",
            DiagnosticCode::E5001NonSendThreadTransfer => "E5001",
            DiagnosticCode::E5002MissingSpawnCapability => "E5002",
        }
    }
}

impl fmt::Display for DiagnosticCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Secondary span providing context (e.g., prior move site or first mutable borrow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedSpan {
    pub span: Span,
    pub label: String,
}

/// A structured checker diagnostic supporting human and JSON rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: DiagnosticCode,
    pub severity: Severity,
    pub span: Span,
    pub message: String,
    pub reason: String,
    pub suggestion: Option<String>,
    pub related: Vec<RelatedSpan>,
}

impl Diagnostic {
    pub fn error(
        code: DiagnosticCode,
        span: Span,
        message: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            code,
            severity: Severity::Error,
            span,
            message: message.into(),
            reason: reason.into(),
            suggestion: None,
            related: Vec::new(),
        }
    }

    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }

    pub fn with_related(mut self, span: Span, label: impl Into<String>) -> Self {
        self.related.push(RelatedSpan {
            span,
            label: label.into(),
        });
        self
    }

    /// Renders a human-friendly multi-line diagnostic report.
    /// If `source` is provided and `span.line >= 1`, includes the source line and caret marker.
    pub fn render_human(&self, source: Option<&str>) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{}[{}]: {}\n",
            self.severity.as_str(),
            self.code.as_str(),
            self.message
        ));
        out.push_str(&format!("  --> {}\n", self.span.display_location()));

        if let Some(src) = source
            && self.span.line >= 1
            && let Some(line_str) = src.lines().nth(self.span.line - 1)
        {
            let line_num = self.span.line.to_string();
            let pad = " ".repeat(line_num.len());
            out.push_str(&format!("   {pad} |\n"));
            out.push_str(&format!("   {line_num} | {line_str}\n"));
            let caret_offset = self.span.col.saturating_sub(1);
            let caret_len = if self.span.end > self.span.start {
                (self.span.end - self.span.start)
                    .min(line_str.len().saturating_sub(caret_offset))
                    .max(1)
            } else {
                1
            };
            out.push_str(&format!(
                "   {pad} | {}{}\n",
                " ".repeat(caret_offset),
                "^".repeat(caret_len)
            ));
        }

        out.push_str(&format!("   = reason: {}\n", self.reason));
        for rel in &self.related {
            out.push_str(&format!(
                "   = note: {} (at {})\n",
                rel.label,
                rel.span.display_location()
            ));
        }
        if let Some(ref hint) = self.suggestion {
            out.push_str(&format!("   = help: {hint}\n"));
        }
        out
    }

    /// Serializes this diagnostic as a valid JSON object.
    pub fn render_json(&self) -> String {
        let mut out = String::new();
        write_diagnostic_json(&mut out, self);
        out
    }
}

/// Static verification outcome for a `where` contract check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractVerdict {
    /// Statically proven to hold for all executions via constant/interval analysis.
    StaticallyProven,
    /// Cannot be statically proven or refuted; runtime trap check is required.
    RuntimeTrapRequired,
    /// Statically proven to fail; rejected at compile time.
    StaticallyViolated,
}

impl ContractVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            ContractVerdict::StaticallyProven => "StaticallyProven",
            ContractVerdict::RuntimeTrapRequired => "RuntimeTrapRequired",
            ContractVerdict::StaticallyViolated => "StaticallyViolated",
        }
    }
}

/// Record of a single evaluated `where` contract obligation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractRecord {
    pub context: String,
    pub predicate: String,
    pub span: Span,
    pub verdict: ContractVerdict,
    pub detail: String,
}

/// Complete result returned by `check_module`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub diagnostics: Vec<Diagnostic>,
    pub contracts: Vec<ContractRecord>,
    /// Final inferred types for each function's parameters and local bindings:
    /// `(fn_name, var_name) -> Type`.
    pub inferred_locals: HashMap<(String, String), Type>,
    /// Struct/enum types implementing `Drop` (directly or transitively).
    pub types_with_drop: BTreeSet<String>,
    /// Deterministic LIFO scope-exit drop schedule per function:
    /// `fn_name -> [(binding_name, type_name), ...]`.
    pub drop_schedule: BTreeMap<String, Vec<(String, String)>>,
}

impl CheckReport {
    pub fn is_ok(&self) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }

    pub fn has_error(&self, code: DiagnosticCode) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error && d.code == code)
    }

    /// Returns `true` if at least one contract record exists at `span` and every
    /// contract obligation recorded at `span` was `ContractVerdict::StaticallyProven`.
    pub fn is_contract_statically_proven(&self, span: &Span) -> bool {
        let mut found = false;
        for record in &self.contracts {
            if &record.span == span {
                found = true;
                if record.verdict != ContractVerdict::StaticallyProven {
                    return false;
                }
            }
        }
        found
    }

    /// Returns all unique spans whose contract obligations were statically proven
    /// and can be eliminated by downstream MIR lowering.
    pub fn proven_contract_spans(&self) -> Vec<Span> {
        let mut spans = Vec::new();
        for record in &self.contracts {
            if record.verdict == ContractVerdict::StaticallyProven
                && self.is_contract_statically_proven(&record.span)
                && !spans.contains(&record.span)
            {
                spans.push(record.span.clone());
            }
        }
        spans
    }

    /// Looks up the final inferred type of a parameter or local variable in a function.
    pub fn inferred_local_type(&self, fn_name: &str, var_name: &str) -> Option<&Type> {
        self.inferred_locals
            .get(&(fn_name.to_string(), var_name.to_string()))
    }

    /// Renders all diagnostics in human-friendly form.
    pub fn render_human(&self, source: Option<&str>) -> String {
        if self.diagnostics.is_empty() {
            return "ok: 0 errors, 0 warnings\n".to_string();
        }
        let mut out = String::new();
        for diag in &self.diagnostics {
            out.push_str(&diag.render_human(source));
            out.push('\n');
        }
        out.push_str(&format!(
            "summary: {} error(s), {} warning(s)\n",
            self.error_count(),
            self.warning_count()
        ));
        out
    }

    /// Renders the full report (diagnostics + contract verdicts) as machine-readable JSON.
    pub fn render_json(&self) -> String {
        let mut out = String::from("{");
        out.push_str(&format!("\"ok\":{},", self.is_ok()));
        out.push_str(&format!("\"error_count\":{},", self.error_count()));
        out.push_str(&format!("\"warning_count\":{},", self.warning_count()));

        out.push_str("\"diagnostics\":[");
        for (i, diag) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_diagnostic_json(&mut out, diag);
        }
        out.push_str("],\"contracts\":[");
        for (i, c) in self.contracts.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('{');
            out.push_str("\"context\":");
            push_json_str(&mut out, &c.context);
            out.push_str(",\"predicate\":");
            push_json_str(&mut out, &c.predicate);
            out.push_str(",\"span\":");
            write_span_json(&mut out, &c.span);
            out.push_str(",\"verdict\":");
            push_json_str(&mut out, c.verdict.as_str());
            out.push_str(",\"detail\":");
            push_json_str(&mut out, &c.detail);
            out.push('}');
        }
        out.push_str("],\"inferred_locals\":{");
        let sorted_locals: BTreeMap<(&str, &str), &Type> = self
            .inferred_locals
            .iter()
            .map(|((f, v), ty)| ((f.as_str(), v.as_str()), ty))
            .collect();
        for (i, ((fn_name, var_name), ty)) in sorted_locals.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_json_str(&mut out, &format!("{fn_name}::{var_name}"));
            out.push(':');
            push_json_str(&mut out, &ty.to_string());
        }
        out.push_str("}}");
        out
    }
}

fn write_span_json(out: &mut String, span: &Span) {
    out.push('{');
    out.push_str("\"file\":");
    push_json_str(out, &span.file);
    out.push_str(&format!(
        ",\"start\":{},\"end\":{},\"line\":{},\"col\":{}",
        span.start, span.end, span.line, span.col
    ));
    out.push('}');
}

fn write_diagnostic_json(out: &mut String, diag: &Diagnostic) {
    out.push('{');
    out.push_str("\"code\":");
    push_json_str(out, diag.code.as_str());
    out.push_str(",\"severity\":");
    push_json_str(out, diag.severity.as_str());
    out.push_str(",\"span\":");
    write_span_json(out, &diag.span);
    out.push_str(",\"message\":");
    push_json_str(out, &diag.message);
    out.push_str(",\"reason\":");
    push_json_str(out, &diag.reason);
    out.push_str(",\"suggestion\":");
    match &diag.suggestion {
        Some(s) => push_json_str(out, s),
        None => out.push_str("null"),
    }
    out.push_str(",\"related\":[");
    for (i, rel) in diag.related.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('{');
        out.push_str("\"span\":");
        write_span_json(out, &rel.span);
        out.push_str(",\"label\":");
        push_json_str(out, &rel.label);
        out.push('}');
    }
    out.push_str("]}");
}

/// Escapes a string according to RFC 8259 JSON string rules.
pub fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
