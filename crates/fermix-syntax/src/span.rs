//! Byte-accurate source spans and line/column mapping for Fermix v0.1.

/// Half-open UTF-8 byte range `[start, end)` within a source buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    /// Creates a new byte span.
    #[inline]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Creates a zero-width span at `offset`.
    #[inline]
    pub const fn point(offset: usize) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    /// Merges two spans into the smallest enclosing span.
    #[inline]
    pub const fn merge(self, other: Self) -> Self {
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }

    /// Returns the byte length of this span.
    #[inline]
    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Returns `true` if the span has zero byte length.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// 1-based line and Unicode scalar column location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineCol {
    pub line: usize,
    pub column: usize,
}

/// Indexed view over a source file for O(log N) byte-offset to line/column lookup.
#[derive(Debug, Clone)]
pub struct SourceFile {
    name: String,
    source: String,
    line_starts: Vec<usize>,
}

impl SourceFile {
    /// Builds a line index for `source`.
    pub fn new(name: impl Into<String>, source: impl Into<String>) -> Self {
        let source = source.into();
        let mut line_starts = vec![0usize];
        for (idx, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self {
            name: name.into(),
            source,
            line_starts,
        }
    }

    /// Returns the file name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the full source text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns the number of lines in the source file.
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Converts a byte offset into a 1-based [`LineCol`].
    ///
    /// Out-of-bounds offsets are clamped to `self.source.len()`.
    pub fn line_col(&self, offset: usize) -> LineCol {
        let clamped = offset.min(self.source.len());
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(next) => next.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let slice = self.source.get(line_start..clamped).unwrap_or_else(|| {
            let mut end = clamped;
            while end > line_start && !self.source.is_char_boundary(end) {
                end -= 1;
            }
            &self.source[line_start..end]
        });
        let column = slice.chars().count() + 1;
        LineCol {
            line: line_idx + 1,
            column,
        }
    }

    /// Returns the text of a 1-based line without trailing `\r` or `\n`.
    pub fn line_text(&self, line: usize) -> Option<&str> {
        if line == 0 || line > self.line_starts.len() {
            return None;
        }
        let start = self.line_starts[line - 1];
        let end = if line < self.line_starts.len() {
            self.line_starts[line]
        } else {
            self.source.len()
        };
        let raw = &self.source[start..end];
        Some(raw.trim_end_matches(['\r', '\n']))
    }

    /// Extracts the source substring covered by `span`, safely clamped to UTF-8 boundaries.
    pub fn slice(&self, span: Span) -> &str {
        let mut start = span.start.min(self.source.len());
        let mut end = span.end.min(self.source.len()).max(start);
        while start > 0 && !self.source.is_char_boundary(start) {
            start -= 1;
        }
        while end < self.source.len() && !self.source.is_char_boundary(end) {
            end += 1;
        }
        &self.source[start..end]
    }
}
