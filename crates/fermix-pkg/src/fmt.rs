//! Deterministic, token-preserving, AST-aware source formatter for Fermix v0.1.
//!
//! Enforces 4-space indentation, clean spacing around operators, braces, and colons,
//! normalized blank lines, comment preservation, and strict idempotence:
//! `format_fermix_source(&format_fermix_source(s)?)? == format_fermix_source(s)?`.

use std::collections::HashSet;

use fermix_syntax::ast::{Block, Item, ItemKind, ModuleFile, StmtKind, WherePredicate};
use fermix_syntax::{Token, TokenKind, lex, parse_named};

/// Formats a Fermix source string deterministically while preserving comments.
///
/// Returns `Err` with rendered diagnostics if `source` has syntax or lexical errors.
pub fn format_fermix_source(source: &str) -> Result<String, String> {
    let parsed = parse_named("<fmt>", source);
    if parsed.has_errors() {
        return Err(parsed.render_diagnostics_human());
    }

    let lexed = lex(source);
    if !lexed.diagnostics.is_empty() {
        return Err(parsed.render_diagnostics_human());
    }

    let tokens: Vec<Token> = lexed
        .tokens
        .into_iter()
        .filter(|t| !matches!(t.kind, TokenKind::Eof))
        .collect();

    let ast_info = AstFormatInfo::collect(&parsed.module);
    let mut formatter = Formatter::new(source, tokens, ast_info);
    Ok(formatter.run())
}

#[derive(Default)]
struct AstFormatInfo {
    /// End byte offsets of `Attribute` nodes so a newline is emitted right after them.
    attr_ends: HashSet<usize>,
    /// Start byte offsets of `error_type` in `FnDecl` / `TypeKind::Fn` to distinguish
    /// binary error-type `!` (`-> T ! E`) from unary logical-not `!x`.
    error_type_starts: HashSet<usize>,
    /// Byte spans `(start, end)` of `where [static] requires/ensures/invariant` expressions
    /// whose redundant outer parentheses should be stripped (ADR-11).
    where_expr_spans: Vec<(usize, usize)>,
}

impl AstFormatInfo {
    fn collect(module: &ModuleFile) -> Self {
        let mut info = Self::default();
        for item in &module.items {
            info.visit_item(item);
        }
        info
    }

    fn visit_item(&mut self, item: &Item) {
        for attr in &item.attrs {
            self.attr_ends.insert(attr.span.end);
        }
        match &item.kind {
            ItemKind::Fn(f) => {
                if let Some(ref err_ty) = f.error_type {
                    self.error_type_starts.insert(err_ty.span.start);
                }
                self.visit_where_clause(&f.where_clause);
                if let Some(ref body) = f.body {
                    self.visit_block(body);
                }
            }
            ItemKind::Subscript(s) => {
                self.visit_where_clause(&s.where_clause);
                if let Some(ref body) = s.body {
                    self.visit_block(body);
                }
            }
            ItemKind::Struct(s) => {
                self.visit_where_clause(&s.where_clause);
                for field in &s.fields {
                    for attr in &field.attrs {
                        self.attr_ends.insert(attr.span.end);
                    }
                }
            }
            ItemKind::Enum(e) => {
                self.visit_where_clause(&e.where_clause);
                for variant in &e.variants {
                    for attr in &variant.attrs {
                        self.attr_ends.insert(attr.span.end);
                    }
                    if let fermix_syntax::ast::VariantPayload::Struct(fields) = &variant.payload {
                        for field in fields {
                            for attr in &field.attrs {
                                self.attr_ends.insert(attr.span.end);
                            }
                        }
                    }
                }
            }
            ItemKind::Interface(iface) => {
                self.visit_where_clause(&iface.where_clause);
                for sub in &iface.items {
                    self.visit_item(sub);
                }
            }
            ItemKind::Impl(imp) => {
                self.visit_where_clause(&imp.where_clause);
                for sub in &imp.items {
                    self.visit_item(sub);
                }
            }
            ItemKind::ComptimeBlock(block) => {
                self.visit_block(block);
            }
            ItemKind::TypeAlias(_) | ItemKind::Const(_) => {}
        }
    }

    fn visit_where_clause(&mut self, preds: &[WherePredicate]) {
        for pred in preds {
            match pred {
                WherePredicate::Requires { expr, .. }
                | WherePredicate::StaticRequires { expr, .. }
                | WherePredicate::Ensures { expr, .. }
                | WherePredicate::StaticEnsures { expr, .. }
                | WherePredicate::Invariant { expr, .. } => {
                    self.where_expr_spans.push((expr.span.start, expr.span.end));
                }
                WherePredicate::TypeBound { .. } => {}
            }
        }
    }

    fn visit_block(&mut self, block: &Block) {
        for stmt in &block.stmts {
            if let StmtKind::Item(item) = &stmt.kind {
                self.visit_item(item);
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Comment<'a> {
    text: &'a str,
    is_line: bool,
    newlines_before: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceMode {
    Block,
    ImportGroup,
}

struct Formatter<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    ast: AstFormatInfo,
    out: String,
    indent: usize,
    at_line_start: bool,
    pending_blank_line: bool,
    paren_depth: usize,
    bracket_depth: usize,
    brace_stack: Vec<BraceMode>,
    in_import: bool,
    in_module_decl: bool,
    prev_kind: Option<TokenKind>,
}

impl<'a> Formatter<'a> {
    fn new(src: &'a str, tokens: Vec<Token>, ast: AstFormatInfo) -> Self {
        Self {
            src,
            tokens,
            ast,
            out: String::with_capacity(src.len() + 64),
            indent: 0,
            at_line_start: true,
            pending_blank_line: false,
            paren_depth: 0,
            bracket_depth: 0,
            brace_stack: Vec::new(),
            in_import: false,
            in_module_decl: false,
            prev_kind: None,
        }
    }

    fn compute_redundant_where_parens(&self) -> HashSet<usize> {
        let mut skip = HashSet::new();
        for &(start, end) in &self.ast.where_expr_spans {
            let Some(mut i) = self.tokens.iter().position(|t| t.span.start == start) else {
                continue;
            };
            let Some(mut j) = self.tokens.iter().rposition(|t| t.span.end == end) else {
                continue;
            };
            while i < j
                && matches!(self.tokens[i].kind, TokenKind::LParen)
                && matches!(self.tokens[j].kind, TokenKind::RParen)
            {
                let mut depth = 0usize;
                let mut wraps_entire_expr = true;
                for (offset, tok) in self.tokens[i..=j].iter().enumerate() {
                    let k = i + offset;
                    match tok.kind {
                        TokenKind::LParen => depth += 1,
                        TokenKind::RParen => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 && k < j {
                                wraps_entire_expr = false;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if wraps_entire_expr && depth == 0 {
                    skip.insert(i);
                    skip.insert(j);
                    i += 1;
                    j = j.saturating_sub(1);
                } else {
                    break;
                }
            }
        }
        skip
    }

    fn run(&mut self) -> String {
        let skip_tokens = self.compute_redundant_where_parens();
        let mut cursor = 0usize;

        for idx in 0..self.tokens.len() {
            let tok = self.tokens[idx].clone();
            let mut next_idx = idx + 1;
            while skip_tokens.contains(&next_idx) {
                next_idx += 1;
            }
            let next_tok = self.tokens.get(next_idx).cloned();

            let gap = &self.src[cursor..tok.span.start];
            let (comments, trailing_newlines_after_comments) = scan_gap(gap);

            // Emit any comments in the gap before this token.
            let mut prev_had_comment = false;
            for comment in &comments {
                let is_trailing_on_prev_line =
                    comment.newlines_before == 0 && self.prev_kind.is_some() && !prev_had_comment;

                if is_trailing_on_prev_line {
                    let restored_newline = if self.at_line_start && self.out.ends_with('\n') {
                        self.out.pop();
                        true
                    } else {
                        false
                    };
                    self.out.push(' ');
                    self.out.push_str(comment.text);
                    if comment.is_line || restored_newline {
                        self.push_newline();
                    }
                } else {
                    if !self.at_line_start {
                        self.push_newline();
                    }
                    if comment.newlines_before >= 2
                        && !self.out.is_empty()
                        && !self.just_opened_brace()
                    {
                        self.pending_blank_line = true;
                    }
                    // If this comment precedes a closing `}`, indent it at the inner block level
                    // (which is still `self.indent` before we dedent for `}`).
                    self.flush_line_prefix();
                    self.out.push_str(comment.text);
                    self.push_newline();
                }
                prev_had_comment = true;
            }

            if skip_tokens.contains(&idx) {
                cursor = tok.span.end;
                continue;
            }

            // Preserve intentional blank lines inside blocks (never right after `{` or before `}`).
            let gap_newlines = trailing_newlines_after_comments;
            if gap_newlines >= 2
                && !self.out.is_empty()
                && !self.just_opened_brace()
                && !matches!(tok.kind, TokenKind::RBrace)
                && !self.brace_stack.is_empty()
            {
                self.pending_blank_line = true;
            }

            // Handle dedent before `}` (unless empty `{}` or inline import group `{a, b}`).
            if matches!(tok.kind, TokenKind::RBrace) {
                let mode = self.brace_stack.pop().unwrap_or(BraceMode::Block);
                if mode == BraceMode::Block {
                    self.indent = self.indent.saturating_sub(1);
                    let is_empty_block =
                        matches!(self.prev_kind, Some(TokenKind::LBrace)) && comments.is_empty();
                    if !is_empty_block && !self.at_line_start {
                        self.push_newline();
                    }
                    // Never leave a blank line immediately before `}`.
                    self.pending_blank_line = false;
                }
            }

            // Emit line prefix or horizontal space before the token.
            if self.at_line_start {
                self.flush_line_prefix();
            } else if let Some(ref prev) = self.prev_kind
                && self.needs_space(prev, &tok, next_tok.as_ref())
            {
                self.out.push(' ');
            }

            // Track structural keywords.
            if matches!(tok.kind, TokenKind::KwImport) && self.brace_stack.is_empty() {
                self.in_import = true;
            } else if matches!(tok.kind, TokenKind::KwModule) && self.brace_stack.is_empty() {
                self.in_module_decl = true;
            }

            // Emit token text verbatim from source.
            let lexeme = &self.src[tok.span.start..tok.span.end];
            self.out.push_str(lexeme);
            self.at_line_start = false;

            // Update delimiter depths.
            match tok.kind {
                TokenKind::LParen => self.paren_depth += 1,
                TokenKind::RParen => self.paren_depth = self.paren_depth.saturating_sub(1),
                TokenKind::LBracket => self.bracket_depth += 1,
                TokenKind::RBracket => self.bracket_depth = self.bracket_depth.saturating_sub(1),
                _ => {}
            }

            // Decide line breaks after this token.
            let is_attr_end = self.ast.attr_ends.contains(&tok.span.end);
            if is_attr_end {
                self.push_newline();
            } else {
                match tok.kind {
                    TokenKind::LBrace => {
                        if self.in_import {
                            self.brace_stack.push(BraceMode::ImportGroup);
                        } else {
                            self.brace_stack.push(BraceMode::Block);
                            self.indent += 1;
                            let next_is_rbrace = next_tok
                                .as_ref()
                                .is_some_and(|n| matches!(n.kind, TokenKind::RBrace))
                                && next_tok.as_ref().is_some_and(|n| {
                                    !gap_has_comments(&self.src[tok.span.end..n.span.start])
                                });
                            if !next_is_rbrace {
                                self.push_newline();
                            }
                        }
                    }
                    TokenKind::RBrace => {
                        let in_import_group = self.in_import;
                        if !in_import_group {
                            let stay_inline = next_tok.as_ref().is_some_and(|n| {
                                matches!(
                                    n.kind,
                                    TokenKind::KwElse
                                        | TokenKind::KwCatch
                                        | TokenKind::Comma
                                        | TokenKind::Semi
                                        | TokenKind::RParen
                                        | TokenKind::RBracket
                                        | TokenKind::Dot
                                        | TokenKind::Question
                                )
                            });
                            if !stay_inline {
                                self.push_newline();
                                if self.brace_stack.is_empty() && next_tok.is_some() {
                                    self.pending_blank_line = true;
                                }
                            }
                        }
                    }
                    TokenKind::Semi => {
                        if self.bracket_depth == 0 {
                            let was_import = self.in_import;
                            let was_module = self.in_module_decl;
                            self.in_import = false;
                            self.in_module_decl = false;
                            self.push_newline();

                            if self.brace_stack.is_empty() && next_tok.is_some() {
                                let next_is_import = next_tok
                                    .as_ref()
                                    .is_some_and(|n| matches!(n.kind, TokenKind::KwImport));
                                if was_module
                                    || (was_import && !next_is_import)
                                    || (!was_import && !was_module)
                                {
                                    self.pending_blank_line = true;
                                }
                            }
                        }
                    }
                    TokenKind::Comma => {
                        let in_block_body = self.paren_depth == 0
                            && self.bracket_depth == 0
                            && matches!(self.brace_stack.last(), Some(BraceMode::Block));
                        if in_block_body {
                            self.push_newline();
                        }
                    }
                    _ => {}
                }
            }

            self.prev_kind = Some(tok.kind);
            cursor = tok.span.end;
        }

        // Emit any trailing comments after the final token.
        let tail_gap = &self.src[cursor..];
        let (tail_comments, _) = scan_gap(tail_gap);
        for (i, comment) in tail_comments.iter().enumerate() {
            let is_trailing = comment.newlines_before == 0 && self.prev_kind.is_some() && i == 0;
            if is_trailing {
                if self.at_line_start && self.out.ends_with('\n') {
                    self.out.pop();
                }
                self.out.push(' ');
                self.out.push_str(comment.text);
                self.push_newline();
            } else {
                if !self.at_line_start {
                    self.push_newline();
                }
                if comment.newlines_before >= 2 && !self.out.is_empty() {
                    self.pending_blank_line = true;
                }
                self.flush_line_prefix();
                self.out.push_str(comment.text);
                self.push_newline();
            }
        }

        // Normalize trailing whitespace and ensure single trailing newline if non-empty.
        while self.out.ends_with('\n') {
            self.out.pop();
        }
        if !self.out.is_empty() {
            self.out.push('\n');
        }

        std::mem::take(&mut self.out)
    }

    fn just_opened_brace(&self) -> bool {
        matches!(self.prev_kind, Some(TokenKind::LBrace))
    }

    fn push_newline(&mut self) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        self.out.push('\n');
        self.at_line_start = true;
    }

    fn flush_line_prefix(&mut self) {
        if self.pending_blank_line && !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
        self.pending_blank_line = false;
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
        self.at_line_start = false;
    }

    fn needs_space(&self, prev: &TokenKind, curr: &Token, next: Option<&Token>) -> bool {
        let c = &curr.kind;

        // Anonymous struct literal `.{ ... }` needs a leading space unless attached to
        // a path/generic (`Foo.{`, `Foo.[T].{`) or immediately after an opening delimiter (`(.{`, `[.{`).
        if matches!(c, TokenKind::Dot) && next.is_some_and(|n| matches!(n.kind, TokenKind::LBrace))
        {
            return !matches!(
                prev,
                TokenKind::Ident(_) | TokenKind::RBracket | TokenKind::LParen | TokenKind::LBracket
            );
        }

        // Never space before these punctuation tokens.
        if matches!(
            c,
            TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::Colon
                | TokenKind::Dot
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::Question
        ) {
            return false;
        }

        // Never space after these prefix/delimiter tokens.
        if matches!(
            prev,
            TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::Dot
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::At
                | TokenKind::Tilde
        ) {
            return false;
        }

        // Inside import group `{a, b}`: no space after `{` or before `}`.
        if self.in_import && (matches!(prev, TokenKind::LBrace) || matches!(c, TokenKind::RBrace)) {
            return false;
        }

        // Empty block `{}`.
        if matches!(prev, TokenKind::LBrace) && matches!(c, TokenKind::RBrace) {
            return false;
        }

        // Opening `(`: no space after identifier, `)`, `]`, `using`, `with`, `abi`, `fn` (fn type `fn(T)`).
        if matches!(c, TokenKind::LParen) {
            return !matches!(
                prev,
                TokenKind::Ident(_)
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::KwUsing
                    | TokenKind::KwWith
                    | TokenKind::KwAbi
                    | TokenKind::KwFn
                    | TokenKind::KwRaw
            );
        }

        // Opening `[`: no space after identifier, `)`, `]`, `.` (generic args / indexing `Slice[u8]`, `f.[T](x)`, `arr[i]`).
        if matches!(c, TokenKind::LBracket) {
            return !matches!(
                prev,
                TokenKind::Ident(_) | TokenKind::RParen | TokenKind::RBracket
            );
        }

        // Unary `-`, `*`, `!`: no space after them when in unary/prefix position.
        if matches!(prev, TokenKind::Minus) && self.was_unary_minus_or_star() {
            return false;
        }
        if matches!(prev, TokenKind::Star) && self.was_pointer_or_deref_star(c) {
            return false;
        }
        if matches!(prev, TokenKind::Bang) {
            // `!` is error-type separator (`-> T ! E`) if `curr` starts an error type in AST.
            return self.ast.error_type_starts.contains(&curr.span.start);
        }

        // Before `!`: space if it's the error-type separator (`-> T ! E`).
        if matches!(c, TokenKind::Bang) {
            let is_error_sep =
                next.is_some_and(|n| self.ast.error_type_starts.contains(&n.span.start));
            if is_error_sep {
                return true;
            }
            // Unary `!`: space after keywords/operators/etc., already handled by LParen/LBracket above.
            return true;
        }

        // Everything else gets a single space!
        true
    }

    fn was_unary_minus_or_star(&self) -> bool {
        // Check the token immediately before `prev` by looking at `self.out` end?
        // Actually we can inspect what came before `-` in `self.out`:
        // If `self.out` ends with `" -"` and before that was an operator/keyword/delim, it's unary.
        // Even simpler and exact: inspect the char/token before the `-` we just pushed!
        let trimmed = self.out.strip_suffix('-').unwrap_or(&self.out).trim_end();
        if trimmed.is_empty() {
            return true;
        }
        if let Some(last_ch) = trimmed.chars().last()
            && matches!(
                last_ch,
                '(' | '['
                    | '{'
                    | ','
                    | ';'
                    | ':'
                    | '='
                    | '+'
                    | '-'
                    | '*'
                    | '/'
                    | '%'
                    | '&'
                    | '|'
                    | '^'
                    | '<'
                    | '>'
                    | '!'
                    | '~'
                    | '.'
            )
        {
            return true;
        }
        // Check trailing keyword before `-`.
        let word = trailing_ident(trimmed);
        matches!(
            word,
            "return"
                | "fail"
                | "break"
                | "if"
                | "while"
                | "match"
                | "in"
                | "let"
                | "var"
                | "as"
                | "catch"
                | "requires"
                | "ensures"
                | "invariant"
        )
    }

    fn was_pointer_or_deref_star(&self, next_kind: &TokenKind) -> bool {
        if matches!(next_kind, TokenKind::KwVar) {
            return true;
        }
        let trimmed = self.out.strip_suffix('*').unwrap_or(&self.out).trim_end();
        if trimmed.is_empty() {
            return true;
        }
        if let Some(last_ch) = trimmed.chars().last()
            && matches!(
                last_ch,
                '(' | '['
                    | '{'
                    | ','
                    | ';'
                    | ':'
                    | '='
                    | '+'
                    | '-'
                    | '*'
                    | '/'
                    | '%'
                    | '&'
                    | '|'
                    | '^'
                    | '<'
                    | '>'
                    | '!'
                    | '~'
            )
        {
            return true;
        }
        let word = trailing_ident(trimmed);
        matches!(
            word,
            "return"
                | "fail"
                | "break"
                | "if"
                | "while"
                | "match"
                | "in"
                | "let"
                | "var"
                | "as"
                | "catch"
        )
    }
}

fn trailing_ident(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        i -= 1;
    }
    &s[i..]
}

fn gap_has_comments(gap: &str) -> bool {
    let (comments, _) = scan_gap(gap);
    !comments.is_empty()
}

/// Scans a trivia gap (whitespace + comments) between two tokens.
/// Returns `(comments, newlines_after_last_comment_or_total_newlines)`.
fn scan_gap(gap: &str) -> (Vec<Comment<'_>>, usize) {
    let bytes = gap.as_bytes();
    let mut pos = 0usize;
    let mut comments = Vec::new();
    let mut pending_newlines = 0usize;

    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\n' {
            pending_newlines += 1;
            pos += 1;
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\r') {
            pos += 1;
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            let start = pos;
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            let text = gap[start..pos].trim_end_matches([' ', '\t', '\r']);
            comments.push(Comment {
                text,
                is_line: true,
                newlines_before: pending_newlines,
            });
            pending_newlines = 0;
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let start = pos;
            pos += 2;
            let mut depth = 1usize;
            while pos < bytes.len() && depth > 0 {
                if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                    depth += 1;
                    pos += 2;
                } else if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            let text = &gap[start..pos];
            comments.push(Comment {
                text,
                is_line: false,
                newlines_before: pending_newlines,
            });
            pending_newlines = 0;
            continue;
        }
        pos += 1;
    }

    (comments, pending_newlines)
}
