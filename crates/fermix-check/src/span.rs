//! Source span metadata for diagnostics and contract tracking.

/// A byte-offset and line/column span within a source file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Span {
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

impl Span {
    /// Creates a new source span.
    pub fn new(file: impl Into<String>, start: usize, end: usize, line: usize, col: usize) -> Self {
        Self {
            file: file.into(),
            start,
            end,
            line,
            col,
        }
    }

    /// Creates a compact span for synthetic or test HIR nodes.
    pub fn synthetic(file: impl Into<String>, line: usize, col: usize) -> Self {
        Self {
            file: file.into(),
            start: 0,
            end: 0,
            line,
            col,
        }
    }

    /// Returns a formatted `file:line:col` location string.
    pub fn display_location(&self) -> String {
        format!("{}:{}:{}", self.file, self.line, self.col)
    }
}
