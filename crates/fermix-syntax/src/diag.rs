//! Structured diagnostics with human-readable and deterministic JSON rendering.

use crate::span::{SourceFile, Span};
use std::fmt::Write as _;

/// Diagnostic severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    /// Returns the canonical lowercase name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }
}

/// Secondary span annotation attached to a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub span: Span,
    pub message: Option<String>,
}

impl Label {
    /// Creates a secondary label with a message.
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: Some(message.into()),
        }
    }
}

/// A compiler frontend diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub labels: Vec<Label>,
    pub help: Option<String>,
}

impl Diagnostic {
    /// Creates a new error diagnostic.
    pub fn error(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self {
            code,
            severity: Severity::Error,
            message: message.into(),
            span,
            labels: Vec::new(),
            help: None,
        }
    }

    /// Creates a new warning diagnostic.
    pub fn warning(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self {
            code,
            severity: Severity::Warning,
            message: message.into(),
            span,
            labels: Vec::new(),
            help: None,
        }
    }

    /// Attaches a secondary label.
    pub fn with_label(mut self, span: Span, message: impl Into<String>) -> Self {
        self.labels.push(Label::new(span, message));
        self
    }

    /// Attaches a help hint.
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Renders this diagnostic in a human-readable format with source context and carets.
    pub fn render_human(&self, source: &SourceFile) -> String {
        let mut out = String::new();
        let start_lc = source.line_col(self.span.start);
        let end_lc = source.line_col(self.span.end);

        let _ = writeln!(
            out,
            "{}[{}]: {}",
            self.severity.as_str(),
            self.code,
            self.message
        );
        let _ = writeln!(
            out,
            " --> {}:{}:{}",
            source.name(),
            start_lc.line,
            start_lc.column
        );

        if let Some(line_text) = source.line_text(start_lc.line) {
            let line_num = start_lc.line.to_string();
            let gutter = " ".repeat(line_num.len());
            let _ = writeln!(out, "{gutter} |");
            let _ = writeln!(out, "{line_num} | {line_text}");

            let col_offset = start_lc.column.saturating_sub(1);
            let caret_len = if start_lc.line == end_lc.line && end_lc.column > start_lc.column {
                end_lc.column - start_lc.column
            } else {
                1
            };
            let _ = writeln!(
                out,
                "{gutter} | {}{}",
                " ".repeat(col_offset),
                "^".repeat(caret_len)
            );
        }

        for label in &self.labels {
            let lc = source.line_col(label.span.start);
            if let Some(msg) = &label.message {
                let _ = writeln!(
                    out,
                    "   = note ({}:{}:{}): {}",
                    source.name(),
                    lc.line,
                    lc.column,
                    msg
                );
            }
        }

        if let Some(help) = &self.help {
            let _ = writeln!(out, "   = help: {help}");
        }

        out
    }
}

/// Renders a slice of diagnostics as human-readable text.
pub fn render_diagnostics_human(source: &SourceFile, diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    for (idx, diag) in diagnostics.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&diag.render_human(source));
    }
    out
}

/// Renders a slice of diagnostics as deterministic, canonical JSON (RFC 8259).
///
/// Keys are always emitted in a fixed order with zero external dependencies.
pub fn render_diagnostics_json(source: &SourceFile, diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    out.push_str("{\"file\":");
    write_json_string(&mut out, source.name());
    out.push_str(",\"diagnostics\":[");

    for (idx, diag) in diagnostics.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let start_lc = source.line_col(diag.span.start);
        let end_lc = source.line_col(diag.span.end);

        out.push_str("{\"code\":");
        write_json_string(&mut out, diag.code);
        out.push_str(",\"severity\":");
        write_json_string(&mut out, diag.severity.as_str());
        out.push_str(",\"message\":");
        write_json_string(&mut out, &diag.message);
        let _ = write!(
            out,
            ",\"span\":{{\"start\":{},\"end\":{},\"start_line\":{},\"start_col\":{},\"end_line\":{},\"end_col\":{}}}",
            diag.span.start,
            diag.span.end,
            start_lc.line,
            start_lc.column,
            end_lc.line,
            end_lc.column,
        );

        out.push_str(",\"labels\":[");
        for (l_idx, label) in diag.labels.iter().enumerate() {
            if l_idx > 0 {
                out.push(',');
            }
            let l_start = source.line_col(label.span.start);
            let l_end = source.line_col(label.span.end);
            let _ = write!(
                out,
                "{{\"span\":{{\"start\":{},\"end\":{},\"start_line\":{},\"start_col\":{},\"end_line\":{},\"end_col\":{}}},\"message\":",
                label.span.start,
                label.span.end,
                l_start.line,
                l_start.column,
                l_end.line,
                l_end.column,
            );
            match &label.message {
                Some(msg) => write_json_string(&mut out, msg),
                None => out.push_str("null"),
            }
            out.push('}');
        }
        out.push_str("],\"help\":");
        match &diag.help {
            Some(help) => write_json_string(&mut out, help),
            None => out.push_str("null"),
        }
        out.push('}');
    }

    out.push_str("]}");
    out
}

fn write_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
