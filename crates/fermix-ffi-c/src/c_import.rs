//! Zero-dependency C11/C23 header lexer, parser, and Fermix FFI binding emitter.
//!
//! Parses real-world C headers containing comments, `#define` constants, `struct`,
//! `typedef struct`, `enum`, `typedef`, fixed-width integer/float types, pointers,
//! arrays, and function prototypes into a structured [`CModule`] IR and emits clean
//! Fermix source (`frozen struct ...` + `extern "C" fn ...`).

use std::fmt::Write as _;

use crate::types::{
    CConstDecl, CConstValue, CEnumDecl, CEnumVariant, CFieldDecl, CFunctionDecl, CModule,
    CParamDecl, CStructDecl, CType, CTypedefDecl, FfiDiagnostic,
};

/// Result of importing a C header: both the structured IR and emitted Fermix bindings.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportResult {
    pub module: CModule,
    pub fermix_source: String,
}

/// Parses a C11/C23 header into structured [`CModule`] IR and generates Fermix bindings.
pub fn import_c_header(module_name: impl Into<String>, header_src: &str) -> ImportResult {
    let module = parse_c_header(module_name, header_src);
    let fermix_source = emit_fermix_bindings(&module);
    ImportResult {
        module,
        fermix_source,
    }
}

/// Parses a C11/C23 header into a structured [`CModule`] IR without panicking on
/// unsupported C constructs (which are recorded as warning diagnostics).
pub fn parse_c_header(module_name: impl Into<String>, header_src: &str) -> CModule {
    let mut module = CModule::new(module_name);
    let (tokens, preproc_consts, preproc_diags) = lex_c_header(header_src);
    module.constants.extend(preproc_consts);
    module.diagnostics.extend(preproc_diags);

    let mut parser = CParser::new(tokens, &mut module);
    parser.parse_translation_unit();
    module
}

/// Emits clean Fermix source (`frozen struct ...` + `extern "C" fn ...`) from a [`CModule`].
pub fn emit_fermix_bindings(module: &CModule) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "// Auto-generated Fermix FFI bindings from C header `{}`",
        module.name
    );

    if !module.diagnostics.is_empty() {
        for diag in &module.diagnostics {
            let _ = writeln!(out, "// [{diag}]");
        }
    }

    if !module.constants.is_empty() {
        out.push('\n');
        for c in &module.constants {
            match &c.value {
                CConstValue::Int(v) => {
                    let _ = writeln!(out, "pub const {}: i64 = {v};", c.name);
                }
                CConstValue::Float(v) => {
                    let mut lit = format!("{v}");
                    if !lit.contains('.') && !lit.contains('e') && !lit.contains('E') {
                        lit.push_str(".0");
                    }
                    let _ = writeln!(out, "pub const {}: f64 = {lit};", c.name);
                }
                CConstValue::Str(s) => {
                    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
                    let _ = writeln!(out, "pub const {}: str = \"{escaped}\";", c.name);
                }
            }
        }
    }

    for e in &module.enums {
        out.push('\n');
        let _ = writeln!(out, "pub frozen enum {} {{", e.effective_name());
        for v in &e.variants {
            if let Some(val) = v.value {
                let _ = writeln!(out, "    {} = {val},", v.name);
            } else {
                let _ = writeln!(out, "    {},", v.name);
            }
        }
        out.push_str("}\n");
    }

    for s in &module.structs {
        out.push('\n');
        if s.is_opaque {
            let _ = writeln!(out, "// Opaque C struct `{}`", s.effective_name());
            let _ = writeln!(out, "pub type {};", s.effective_name());
        } else {
            let _ = writeln!(out, "pub frozen struct {} {{", s.effective_name());
            for f in &s.fields {
                let _ = writeln!(out, "    pub {}: {},", f.name, f.ty.to_fermix_type());
            }
            out.push_str("}\n");
        }
    }

    if !module.typedefs.is_empty() {
        out.push('\n');
        for td in &module.typedefs {
            let _ = writeln!(
                out,
                "pub type {} = {};",
                td.alias,
                td.target.to_fermix_type()
            );
        }
    }

    if !module.functions.is_empty() {
        out.push('\n');
        for f in &module.functions {
            if f.is_variadic {
                let _ = writeln!(
                    out,
                    "// warning: C function `{}` is variadic; variadic tail omitted",
                    f.name
                );
            }
            let params: Vec<String> = f
                .params
                .iter()
                .map(|p| p.ty.format_fermix_param(&p.name))
                .collect();
            let ret = f.ret.to_fermix_type();
            let _ = writeln!(
                out,
                "pub extern \"C\" fn {}({}) -> {ret};",
                f.name,
                params.join(", ")
            );
        }
    }

    out
}

// ============================================================================
// Lexer & Preprocessor Scanner
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    IntLit(i128),
    StrLit(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Star,
    Eq,
    Colon,
    Ellipsis,
    Plus,
    Minus,
    Tilde,
    Shl,
    Shr,
    Pipe,
    Amp,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
}

/// Joins physical lines ending with `\` while preserving line count via empty lines.
fn preprocess_line_continuations(src: &str) -> Vec<(usize, String)> {
    let raw_lines: Vec<&str> = src.lines().collect();
    let mut logical = Vec::with_capacity(raw_lines.len());
    let mut i = 0;
    while i < raw_lines.len() {
        let start_line = i + 1;
        let mut combined = raw_lines[i].to_string();
        while combined.ends_with('\\') && i + 1 < raw_lines.len() {
            combined.pop();
            i += 1;
            combined.push_str(raw_lines[i]);
        }
        logical.push((start_line, combined));
        i += 1;
    }
    logical
}

fn lex_c_header(src: &str) -> (Vec<Token>, Vec<CConstDecl>, Vec<FfiDiagnostic>) {
    let mut tokens = Vec::new();
    let mut constants = Vec::new();
    let mut diags = Vec::new();

    let logical_lines = preprocess_line_continuations(src);

    // Track `#ifdef __cplusplus` conditional blocks so C++ `extern "C" {` wrappers
    // inside dual C/C++ headers do not leave stray braces when parsing as C.
    let mut cpp_skip_depth: usize = 0;
    let mut in_block_comment = false;

    for (line_num, line_text) in logical_lines {
        let trimmed = line_text.trim_start();
        if !in_block_comment && trimmed.starts_with('#') {
            let directive = trimmed[1..].trim_start();
            if let Some(rest) = directive.strip_prefix("ifdef") {
                let sym = rest.trim();
                if cpp_skip_depth > 0 || sym == "__cplusplus" {
                    cpp_skip_depth += 1;
                }
                continue;
            }
            if let Some(rest) = directive.strip_prefix("ifndef") {
                let _ = rest;
                if cpp_skip_depth > 0 {
                    cpp_skip_depth += 1;
                }
                continue;
            }
            if let Some(rest) = directive.strip_prefix("if")
                && rest.starts_with(|c: char| c.is_whitespace() || c == '(')
            {
                if cpp_skip_depth > 0 || rest.contains("__cplusplus") {
                    cpp_skip_depth += 1;
                }
                continue;
            }
            if directive.starts_with("else") || directive.starts_with("elif") {
                if cpp_skip_depth == 1 {
                    cpp_skip_depth = 0;
                }
                continue;
            }
            if directive.starts_with("endif") {
                cpp_skip_depth = cpp_skip_depth.saturating_sub(1);
                continue;
            }

            if cpp_skip_depth == 0
                && let Some(rest) = directive.strip_prefix("define")
                && rest.starts_with(|c: char| c.is_whitespace())
            {
                parse_define_directive(rest.trim_start(), line_num, &mut constants, &mut diags);
            }
            continue;
        }

        if cpp_skip_depth > 0 {
            continue;
        }

        lex_line(
            &line_text,
            line_num,
            &mut in_block_comment,
            &mut tokens,
            &mut diags,
        );
    }

    if in_block_comment {
        diags.push(FfiDiagnostic::warning(
            1,
            1,
            "unterminated block comment `/*` in C header",
        ));
    }

    let eof_line = tokens.last().map_or(1, |t| t.line);
    tokens.push(Token {
        kind: TokenKind::Eof,
        line: eof_line,
        col: 1,
    });

    (tokens, constants, diags)
}

fn strip_c_comments_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        if in_str {
            out.push(bytes[i] as char);
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if bytes[i] == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn parse_define_directive(
    rest: &str,
    line_num: usize,
    constants: &mut Vec<CConstDecl>,
    diags: &mut Vec<FfiDiagnostic>,
) {
    let mut name_end = 0;
    for (idx, ch) in rest.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            name_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if name_end == 0 {
        return;
    }
    let name = &rest[..name_end];
    let after_name = &rest[name_end..];

    // Function-like macro: `#define FOO(x) ...` (no whitespace before `(`).
    if after_name.starts_with('(') {
        diags.push(FfiDiagnostic::warning(
            line_num,
            1,
            format!(
                "function-like macro `#define {name}(...)` cannot be imported as a Fermix constant"
            ),
        ));
        return;
    }

    let cleaned = strip_c_comments_single_line(after_name);
    let val_str = cleaned.trim();
    if val_str.is_empty() {
        // Header guard `#define MY_HEADER_H` — silently ignore.
        return;
    }

    let unwrapped = strip_outer_parens(val_str);
    if let Some(int_val) = parse_c_int_literal(unwrapped) {
        constants.push(CConstDecl {
            name: name.to_string(),
            value: CConstValue::Int(int_val),
            raw_literal: val_str.to_string(),
        });
    } else if let Some(float_val) = parse_c_float_literal(unwrapped) {
        constants.push(CConstDecl {
            name: name.to_string(),
            value: CConstValue::Float(float_val),
            raw_literal: val_str.to_string(),
        });
    } else if unwrapped.starts_with('"') && unwrapped.ends_with('"') && unwrapped.len() >= 2 {
        let inner = &unwrapped[1..unwrapped.len() - 1];
        constants.push(CConstDecl {
            name: name.to_string(),
            value: CConstValue::Str(inner.to_string()),
            raw_literal: val_str.to_string(),
        });
    } else if matches!(
        name,
        "FMX_RESTRICT" | "FMX_INLINE" | "FMX_MAYBE_UNUSED" | "FMX_ALIGNOF" | "FMX_UNLIKELY"
    ) {
        // Fermix C89/C99/C23 portability qualifier macro; skip silently.
    } else {
        diags.push(FfiDiagnostic::warning(
            line_num,
            1,
            format!("complex `#define {name} {val_str}` skipped (only numeric/string constants are imported)"),
        ));
    }
}

fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        if trimmed.starts_with('(') && trimmed.ends_with(')') {
            let inner = &trimmed[1..trimmed.len() - 1];
            let mut depth = 0i32;
            let mut balanced = true;
            for ch in inner.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth < 0 {
                            balanced = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if balanced && depth == 0 {
                s = inner;
                continue;
            }
        }
        return trimmed;
    }
}

fn parse_c_int_literal(raw: &str) -> Option<i128> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r.trim_start())
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r.trim_start())
    } else {
        (false, s)
    };

    // Strip standard C integer suffixes (`u`, `U`, `l`, `L`, `ul`, `ull`, `ll`, etc.).
    let core = rest.trim_end_matches(['u', 'U', 'l', 'L']);
    if core.is_empty() {
        return None;
    }

    let cleaned = core.replace('\'', ""); // C23 digit separator `'`.
    let parsed = if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        i128::from_str_radix(hex, 16).ok()?
    } else if let Some(bin) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        i128::from_str_radix(bin, 2).ok()?
    } else if cleaned.starts_with('0')
        && cleaned.len() > 1
        && cleaned.chars().all(|c| c.is_ascii_digit())
    {
        i128::from_str_radix(&cleaned[1..], 8).ok()?
    } else {
        cleaned.parse::<i128>().ok()?
    };

    Some(if neg { -parsed } else { parsed })
}

fn parse_c_float_literal(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with("0x") || s.starts_with("0X") {
        return None;
    }
    let core = s.trim_end_matches(['f', 'F', 'l', 'L']);
    if !core.contains('.') && !core.contains('e') && !core.contains('E') {
        return None;
    }
    let cleaned = core.replace('\'', "");
    cleaned.parse::<f64>().ok()
}

fn lex_line(
    line: &str,
    line_num: usize,
    in_block_comment: &mut bool,
    tokens: &mut Vec<Token>,
    diags: &mut Vec<FfiDiagnostic>,
) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if *in_block_comment {
            if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        if i + 1 < len && b == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        if i + 1 < len && b == b'/' && bytes[i + 1] == b'*' {
            *in_block_comment = true;
            i += 2;
            continue;
        }

        let col = i + 1;

        if b == b'"' {
            i += 1;
            let mut s = String::new();
            while i < len && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 1;
                    s.push(bytes[i] as char);
                } else {
                    s.push(bytes[i] as char);
                }
                i += 1;
            }
            if i < len {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::StrLit(s),
                line: line_num,
                col,
            });
            continue;
        }

        if b == b'\'' {
            i += 1;
            let val = if i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 1;
                    let esc = match bytes[i] {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'0' => 0,
                        other => other,
                    };
                    i += 1;
                    i128::from(esc)
                } else {
                    let c = bytes[i];
                    i += 1;
                    i128::from(c)
                }
            } else {
                0
            };
            while i < len && bytes[i] != b'\'' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::IntLit(val),
                line: line_num,
                col,
            });
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Ident(line[start..i].to_string()),
                line: line_num,
                col,
            });
            continue;
        }

        if b.is_ascii_digit() {
            let start = i;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'\'' || bytes[i] == b'_')
            {
                i += 1;
            }
            let raw = &line[start..i];
            if let Some(v) = parse_c_int_literal(raw) {
                tokens.push(Token {
                    kind: TokenKind::IntLit(v),
                    line: line_num,
                    col,
                });
            } else {
                diags.push(FfiDiagnostic::warning(
                    line_num,
                    col,
                    format!("could not parse numeric literal `{raw}`"),
                ));
            }
            continue;
        }

        if i + 2 < len && b == b'.' && bytes[i + 1] == b'.' && bytes[i + 2] == b'.' {
            tokens.push(Token {
                kind: TokenKind::Ellipsis,
                line: line_num,
                col,
            });
            i += 3;
            continue;
        }

        if i + 1 < len && b == b'<' && bytes[i + 1] == b'<' {
            tokens.push(Token {
                kind: TokenKind::Shl,
                line: line_num,
                col,
            });
            i += 2;
            continue;
        }

        if i + 1 < len && b == b'>' && bytes[i + 1] == b'>' {
            tokens.push(Token {
                kind: TokenKind::Shr,
                line: line_num,
                col,
            });
            i += 2;
            continue;
        }

        let single = match b {
            b'{' => Some(TokenKind::LBrace),
            b'}' => Some(TokenKind::RBrace),
            b'(' => Some(TokenKind::LParen),
            b')' => Some(TokenKind::RParen),
            b'[' => Some(TokenKind::LBracket),
            b']' => Some(TokenKind::RBracket),
            b';' => Some(TokenKind::Semi),
            b',' => Some(TokenKind::Comma),
            b'*' => Some(TokenKind::Star),
            b'=' => Some(TokenKind::Eq),
            b':' => Some(TokenKind::Colon),
            b'+' => Some(TokenKind::Plus),
            b'-' => Some(TokenKind::Minus),
            b'~' => Some(TokenKind::Tilde),
            b'|' => Some(TokenKind::Pipe),
            b'&' => Some(TokenKind::Amp),
            _ => None,
        };

        if let Some(kind) = single {
            tokens.push(Token {
                kind,
                line: line_num,
                col,
            });
        }
        i += 1;
    }
}

// ============================================================================
// Recursive-Descent C11/C23 Header Parser
// ============================================================================

struct CParser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    module: &'a mut CModule,
}

impl<'a> CParser<'a> {
    fn new(tokens: Vec<Token>, module: &'a mut CModule) -> Self {
        Self {
            tokens,
            pos: 0,
            module,
        }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token always present"))
    }

    fn peek_offset(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token always present"))
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn is_ident(&self, kw: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(s) if s == kw)
    }

    fn eat_ident(&mut self, kw: &str) -> bool {
        if self.is_ident(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if &self.peek().kind == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    fn skip_attributes(&mut self) {
        loop {
            // C23 `[[...]]` attributes
            if self.peek().kind == TokenKind::LBracket
                && self.peek_offset(1).kind == TokenKind::LBracket
            {
                self.advance();
                self.advance();
                let mut depth = 2usize;
                while !self.is_eof() && depth > 0 {
                    match self.advance().kind {
                        TokenKind::LBracket => depth += 1,
                        TokenKind::RBracket => depth -= 1,
                        _ => {}
                    }
                }
                continue;
            }
            if let TokenKind::Ident(s) = &self.peek().kind {
                let s_owned = s.clone();
                if matches!(
                    s_owned.as_str(),
                    "__attribute__"
                        | "__attribute"
                        | "__declspec"
                        | "__asm__"
                        | "__asm"
                        | "__nonnull"
                        | "__format__"
                        | "__aligned__"
                ) {
                    self.advance();
                    if self.peek().kind == TokenKind::LParen {
                        self.skip_balanced(TokenKind::LParen, TokenKind::RParen);
                    }
                    continue;
                }
                if matches!(
                    s_owned.as_str(),
                    "__THROW"
                        | "__THROWNL"
                        | "__wur"
                        | "__extension__"
                        | "_Noreturn"
                        | "restrict"
                        | "__restrict"
                        | "__restrict__"
                        | "FMX_RESTRICT"
                        | "FMX_INLINE"
                        | "FMX_MAYBE_UNUSED"
                        | "__LEAF"
                        | "__LEAF_ATTR"
                ) {
                    self.advance();
                    continue;
                }
            }
            break;
        }
    }

    fn skip_balanced(&mut self, open: TokenKind, close: TokenKind) {
        if self.peek().kind != open {
            return;
        }
        self.advance();
        let mut depth = 1usize;
        while !self.is_eof() && depth > 0 {
            let t = self.advance();
            if t.kind == open {
                depth += 1;
            } else if t.kind == close {
                depth -= 1;
            }
        }
    }

    fn skip_to_semi(&mut self) {
        while !self.is_eof() {
            match self.peek().kind {
                TokenKind::Semi => {
                    self.advance();
                    break;
                }
                TokenKind::LBrace => {
                    self.skip_balanced(TokenKind::LBrace, TokenKind::RBrace);
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn parse_translation_unit(&mut self) {
        while !self.is_eof() {
            self.skip_attributes();
            if self.is_eof() {
                break;
            }
            if self.eat(&TokenKind::Semi) || self.eat(&TokenKind::RBrace) {
                continue;
            }

            // `extern "C" { ... }`
            if self.is_ident("extern") && matches!(self.peek_offset(1).kind, TokenKind::StrLit(_)) {
                self.advance(); // extern
                self.advance(); // "C"
                if self.eat(&TokenKind::LBrace) {
                    continue;
                }
            }

            // C11/C23 `_Static_assert(...)` / `static_assert(...)`
            if self.is_ident("_Static_assert") || self.is_ident("static_assert") {
                self.advance();
                if self.peek().kind == TokenKind::LParen {
                    self.skip_balanced(TokenKind::LParen, TokenKind::RParen);
                }
                self.eat(&TokenKind::Semi);
                continue;
            }

            if self.is_ident("typedef") {
                self.parse_typedef();
            } else if self.is_ident("struct") && self.looks_like_standalone_tag_decl() {
                self.parse_struct_decl(false);
            } else if self.is_ident("enum") && self.looks_like_standalone_tag_decl() {
                self.parse_enum_decl(false);
            } else if self.is_ident("union") {
                let tok = self.peek().clone();
                self.module.diagnostics.push(FfiDiagnostic::warning(
                    tok.line,
                    tok.col,
                    "C `union` declaration is not directly representable as a Fermix frozen struct; skipping",
                ));
                self.skip_to_semi();
            } else {
                self.parse_fn_or_var_decl();
            }
        }
    }

    /// Distinguishes `struct Foo { ... };` / `struct Foo;` from `struct Foo bar(void);`.
    fn looks_like_standalone_tag_decl(&self) -> bool {
        match &self.peek_offset(1).kind {
            TokenKind::LBrace => true,
            TokenKind::Ident(_) => matches!(
                self.peek_offset(2).kind,
                TokenKind::LBrace | TokenKind::Semi
            ),
            _ => false,
        }
    }

    fn parse_typedef(&mut self) {
        self.advance(); // consume `typedef`
        self.skip_attributes();

        if self.is_ident("struct") {
            self.parse_struct_decl(true);
            return;
        }
        if self.is_ident("enum") {
            self.parse_enum_decl(true);
            return;
        }
        if self.is_ident("union") {
            let tok = self.peek().clone();
            self.module.diagnostics.push(FfiDiagnostic::warning(
                tok.line,
                tok.col,
                "C `typedef union` is not supported in Fermix frozen structs; skipping",
            ));
            self.skip_to_semi();
            return;
        }

        let start_tok = self.peek().clone();
        let Some(base_ty) = self.parse_type_specifier() else {
            self.module.diagnostics.push(FfiDiagnostic::warning(
                start_tok.line,
                start_tok.col,
                "could not parse `typedef` target type; skipping declaration",
            ));
            self.skip_to_semi();
            return;
        };

        let ty = self.parse_pointer_layers(base_ty);

        // Function pointer typedef: `typedef ret (*Alias)(params);`
        if self.peek().kind == TokenKind::LParen && self.peek_offset(1).kind == TokenKind::Star {
            self.advance(); // (
            self.advance(); // *
            let alias = match self.peek().kind.clone() {
                TokenKind::Ident(name) => {
                    self.advance();
                    name
                }
                _ => "FnPtr".to_string(),
            };
            self.module.diagnostics.push(FfiDiagnostic::warning(
                start_tok.line,
                start_tok.col,
                format!("function pointer typedef `{alias}` mapped to opaque `*u8`"),
            ));
            self.skip_to_semi();
            self.module.typedefs.push(CTypedefDecl {
                alias,
                target: CType::Pointer {
                    pointee: Box::new(CType::Void),
                    is_const: true,
                },
            });
            return;
        }

        let alias = match self.peek().kind.clone() {
            TokenKind::Ident(name) => {
                self.advance();
                name
            }
            _ => {
                self.skip_to_semi();
                return;
            }
        };

        let final_ty = self.parse_array_suffix(ty);
        self.skip_attributes();
        self.eat(&TokenKind::Semi);

        self.module.typedefs.push(CTypedefDecl {
            alias,
            target: final_ty,
        });
    }

    fn parse_struct_decl(&mut self, is_typedef: bool) {
        self.advance(); // consume `struct`
        self.skip_attributes();

        let tag = match self.peek().kind.clone() {
            TokenKind::Ident(name) => {
                self.advance();
                Some(name)
            }
            _ => None,
        };

        let mut fields = Vec::new();
        let is_opaque = if self.eat(&TokenKind::LBrace) {
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                self.skip_attributes();
                if self.peek().kind == TokenKind::RBrace {
                    break;
                }
                if self.eat(&TokenKind::Semi) {
                    continue;
                }
                self.parse_struct_field(&mut fields);
            }
            self.eat(&TokenKind::RBrace);
            false
        } else {
            true
        };

        self.skip_attributes();
        let alias = if is_typedef {
            match self.peek().kind.clone() {
                TokenKind::Ident(name) => {
                    self.advance();
                    Some(name)
                }
                _ => None,
            }
        } else {
            None
        };

        self.skip_attributes();
        self.eat(&TokenKind::Semi);

        if tag.is_some() || alias.is_some() {
            // If we already recorded an opaque forward declaration with the same name and now
            // have the concrete definition, replace it in place.
            let new_decl = CStructDecl {
                tag,
                alias,
                fields,
                is_opaque,
            };
            let eff_name = new_decl.effective_name().to_string();
            if let Some(existing) = self
                .module
                .structs
                .iter_mut()
                .find(|s| s.effective_name() == eff_name)
            {
                if existing.is_opaque && !new_decl.is_opaque {
                    *existing = new_decl;
                }
            } else {
                self.module.structs.push(new_decl);
            }
        }
    }

    fn parse_struct_field(&mut self, fields: &mut Vec<CFieldDecl>) {
        let start_tok = self.peek().clone();
        if self.is_ident("union") {
            self.module.diagnostics.push(FfiDiagnostic::warning(
                start_tok.line,
                start_tok.col,
                "nested `union` field inside struct is not supported; skipping field",
            ));
            self.skip_to_semi();
            return;
        }

        let Some(base_ty) = self.parse_type_specifier() else {
            self.module.diagnostics.push(FfiDiagnostic::warning(
                start_tok.line,
                start_tok.col,
                "could not parse struct field type; skipping field",
            ));
            self.skip_to_semi();
            return;
        };

        loop {
            let field_ty = self.parse_pointer_layers(base_ty.clone());

            // Function pointer field: `void (*cb)(int);`
            if self.peek().kind == TokenKind::LParen && self.peek_offset(1).kind == TokenKind::Star
            {
                self.advance(); // (
                self.advance(); // *
                let name = match self.peek().kind.clone() {
                    TokenKind::Ident(n) => {
                        self.advance();
                        n
                    }
                    _ => "callback".to_string(),
                };
                self.module.diagnostics.push(FfiDiagnostic::warning(
                    start_tok.line,
                    start_tok.col,
                    format!("function pointer field `{name}` mapped to opaque `*u8`"),
                ));
                fields.push(CFieldDecl {
                    name,
                    ty: CType::Pointer {
                        pointee: Box::new(CType::Void),
                        is_const: true,
                    },
                });
                self.skip_to_semi();
                return;
            }

            let name = match self.peek().kind.clone() {
                TokenKind::Ident(n) => {
                    self.advance();
                    n
                }
                _ => {
                    self.skip_to_semi();
                    return;
                }
            };

            // Bitfield: `uint32_t flags : 4;`
            if self.eat(&TokenKind::Colon) {
                let bf_tok = self.peek().clone();
                let _ = self.parse_const_int_expr();
                self.module.diagnostics.push(FfiDiagnostic::warning(
                    bf_tok.line,
                    bf_tok.col,
                    format!(
                        "bitfield `{name}` is not supported in Fermix frozen structs; emitting backing type without bitfield packing"
                    ),
                ));
                fields.push(CFieldDecl { name, ty: field_ty });
            } else {
                let final_ty = self.parse_array_suffix(field_ty);
                fields.push(CFieldDecl { name, ty: final_ty });
            }

            self.skip_attributes();
            if self.eat(&TokenKind::Comma) {
                continue;
            }
            self.eat(&TokenKind::Semi);
            break;
        }
    }

    fn parse_enum_decl(&mut self, is_typedef: bool) {
        self.advance(); // consume `enum`
        self.skip_attributes();

        let tag = match self.peek().kind.clone() {
            TokenKind::Ident(name) => {
                self.advance();
                Some(name)
            }
            _ => None,
        };

        // Optional C23 fixed underlying type: `enum Foo : uint8_t { ... }`
        if self.eat(&TokenKind::Colon) {
            let _ = self.parse_type_specifier();
        }

        let mut variants = Vec::new();
        if self.eat(&TokenKind::LBrace) {
            let mut next_val: i64 = 0;
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                self.skip_attributes();
                let TokenKind::Ident(vname) = self.peek().kind.clone() else {
                    self.advance();
                    continue;
                };
                self.advance();
                let explicit = if self.eat(&TokenKind::Eq) {
                    let v = self.parse_const_int_expr().map(|n| n as i64);
                    if let Some(val) = v {
                        next_val = val;
                    }
                    v
                } else {
                    Some(next_val)
                };
                next_val = next_val.saturating_add(1);
                variants.push(CEnumVariant {
                    name: vname,
                    value: explicit,
                });
                self.eat(&TokenKind::Comma);
            }
            self.eat(&TokenKind::RBrace);
        }

        self.skip_attributes();
        let alias = if is_typedef {
            match self.peek().kind.clone() {
                TokenKind::Ident(name) => {
                    self.advance();
                    Some(name)
                }
                _ => None,
            }
        } else {
            None
        };

        self.skip_attributes();
        self.eat(&TokenKind::Semi);

        if tag.is_some() || alias.is_some() {
            self.module.enums.push(CEnumDecl {
                tag,
                alias,
                variants,
            });
        }
    }

    fn parse_fn_or_var_decl(&mut self) {
        let mut is_extern = false;
        loop {
            self.skip_attributes();
            if self.eat_ident("extern") {
                is_extern = true;
            } else if self.eat_ident("static")
                || self.eat_ident("inline")
                || self.eat_ident("__inline")
                || self.eat_ident("__inline__")
            {
                // Storage/inline specifier.
            } else {
                break;
            }
        }

        let start_tok = self.peek().clone();
        let Some(base_ret) = self.parse_type_specifier() else {
            self.module.diagnostics.push(FfiDiagnostic::warning(
                start_tok.line,
                start_tok.col,
                "unrecognized top-level C declaration; skipping",
            ));
            self.skip_to_semi();
            return;
        };

        let ret_ty = self.parse_pointer_layers(base_ret);
        self.skip_attributes();

        let fn_name = match self.peek().kind.clone() {
            TokenKind::Ident(name) => {
                self.advance();
                name
            }
            _ => {
                self.skip_to_semi();
                return;
            }
        };

        if !self.eat(&TokenKind::LParen) {
            // Global variable declaration (e.g. `extern int errno;`) — skip cleanly.
            self.skip_to_semi();
            return;
        }

        let (params, is_variadic) = self.parse_param_list(&fn_name);
        self.eat(&TokenKind::RParen);
        self.skip_attributes();

        if self.peek().kind == TokenKind::LBrace {
            // Inline function body in header — skip body cleanly.
            self.skip_balanced(TokenKind::LBrace, TokenKind::RBrace);
        } else {
            self.eat(&TokenKind::Semi);
        }

        self.module.functions.push(CFunctionDecl {
            name: fn_name,
            params,
            ret: ret_ty,
            is_variadic,
            is_extern,
        });
    }

    fn parse_param_list(&mut self, fn_name: &str) -> (Vec<CParamDecl>, bool) {
        let mut params = Vec::new();
        let mut is_variadic = false;

        if self.peek().kind == TokenKind::RParen {
            return (params, false);
        }

        // Handle `(void)` zero-parameter C prototype.
        if self.is_ident("void") && self.peek_offset(1).kind == TokenKind::RParen {
            self.advance();
            return (params, false);
        }

        let mut arg_index = 0usize;
        while !self.is_eof() && self.peek().kind != TokenKind::RParen {
            self.skip_attributes();
            if self.peek().kind == TokenKind::Ellipsis {
                let tok = self.advance();
                is_variadic = true;
                self.module.diagnostics.push(FfiDiagnostic::warning(
                    tok.line,
                    tok.col,
                    format!("variadic function `{fn_name}(...)` has limited FFI support"),
                ));
                self.eat(&TokenKind::Comma);
                continue;
            }

            let param_tok = self.peek().clone();
            let Some(base_ty) = self.parse_type_specifier() else {
                self.module.diagnostics.push(FfiDiagnostic::warning(
                    param_tok.line,
                    param_tok.col,
                    format!("could not parse parameter in `{fn_name}`; skipping parameter"),
                ));
                while !self.is_eof()
                    && self.peek().kind != TokenKind::Comma
                    && self.peek().kind != TokenKind::RParen
                {
                    self.advance();
                }
                self.eat(&TokenKind::Comma);
                continue;
            };

            let mut param_ty = self.parse_pointer_layers(base_ty);
            self.skip_attributes();

            // Function pointer parameter: `void (*cb)(int)`
            if self.peek().kind == TokenKind::LParen && self.peek_offset(1).kind == TokenKind::Star
            {
                self.advance(); // (
                self.advance(); // *
                let name = match self.peek().kind.clone() {
                    TokenKind::Ident(n) => {
                        self.advance();
                        n
                    }
                    _ => format!("arg{arg_index}"),
                };
                self.eat(&TokenKind::RParen);
                if self.peek().kind == TokenKind::LParen {
                    self.skip_balanced(TokenKind::LParen, TokenKind::RParen);
                }
                self.module.diagnostics.push(FfiDiagnostic::warning(
                    param_tok.line,
                    param_tok.col,
                    format!("function pointer parameter `{name}` in `{fn_name}` mapped to `*u8`"),
                ));
                params.push(CParamDecl {
                    name,
                    ty: CType::Pointer {
                        pointee: Box::new(CType::Void),
                        is_const: true,
                    },
                });
                arg_index += 1;
                self.eat(&TokenKind::Comma);
                continue;
            }

            let name = match self.peek().kind.clone() {
                TokenKind::Ident(n) => {
                    self.advance();
                    n
                }
                _ => format!("arg{arg_index}"),
            };

            // Array parameter in C decays to pointer: `const double x[3]` or `uint8_t buf[]`
            if self.peek().kind == TokenKind::LBracket {
                self.skip_balanced(TokenKind::LBracket, TokenKind::RBracket);
                param_ty = CType::Pointer {
                    pointee: Box::new(param_ty),
                    is_const: false,
                };
            }

            params.push(CParamDecl { name, ty: param_ty });
            arg_index += 1;
            self.skip_attributes();
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }

        (params, is_variadic)
    }

    /// Parses C type specifiers and qualifiers (`const`, `unsigned long`, `struct Foo`, `int32_t`, etc.)
    /// returning `(base_type, is_const)` encoded by storing constness for pointer layers.
    fn parse_type_specifier(&mut self) -> Option<(CType, bool)> {
        let mut is_const = false;
        let mut is_signed = false;
        let mut is_unsigned = false;
        let mut short_count = 0usize;
        let mut long_count = 0usize;
        let mut base_kw: Option<String> = None;

        loop {
            self.skip_attributes();
            let TokenKind::Ident(ident) = self.peek().kind.clone() else {
                break;
            };
            match ident.as_str() {
                "const" | "__const" => {
                    is_const = true;
                    self.advance();
                }
                "volatile" | "register" => {
                    self.advance();
                }
                "signed" => {
                    is_signed = true;
                    self.advance();
                }
                "unsigned" => {
                    is_unsigned = true;
                    self.advance();
                }
                "short" => {
                    short_count += 1;
                    self.advance();
                }
                "long" => {
                    long_count += 1;
                    self.advance();
                }
                "struct" | "enum" => {
                    self.advance();
                    if let TokenKind::Ident(tag_name) = self.peek().kind.clone() {
                        self.advance();
                        base_kw = Some(tag_name);
                    }
                    // Allow trailing `const` after `struct Foo const *p`.
                    if self.eat_ident("const") || self.eat_ident("__const") {
                        is_const = true;
                    }
                    break;
                }
                "int" | "char" | "void" | "float" | "double" | "bool" | "_Bool" => {
                    base_kw = Some(ident);
                    self.advance();
                    // Allow trailing `const`, e.g., `double const *p`.
                    if self.eat_ident("const") || self.eat_ident("__const") {
                        is_const = true;
                    }
                    break;
                }
                _ => {
                    if base_kw.is_none()
                        && !is_signed
                        && !is_unsigned
                        && short_count == 0
                        && long_count == 0
                    {
                        base_kw = Some(ident);
                        self.advance();
                        if self.eat_ident("const") || self.eat_ident("__const") {
                            is_const = true;
                        }
                    }
                    break;
                }
            }
        }

        let ty = match base_kw.as_deref() {
            Some("void") => CType::Void,
            Some("bool" | "_Bool") => CType::Bool,
            Some("char") => {
                if is_unsigned {
                    CType::UInt8
                } else if is_signed {
                    CType::Int8
                } else {
                    CType::Char
                }
            }
            Some("float") => CType::Float,
            Some("double") => CType::Double,
            Some("int") | None
                if is_signed
                    || is_unsigned
                    || short_count > 0
                    || long_count > 0
                    || base_kw.as_deref() == Some("int") =>
            {
                if short_count > 0 {
                    if is_unsigned {
                        CType::UInt16
                    } else {
                        CType::Int16
                    }
                } else if long_count >= 1 {
                    if is_unsigned {
                        CType::UInt64
                    } else {
                        CType::Int64
                    }
                } else if is_unsigned {
                    CType::UInt32
                } else {
                    CType::Int32
                }
            }
            Some("int8_t") => CType::Int8,
            Some("uint8_t") => CType::UInt8,
            Some("int16_t") => CType::Int16,
            Some("uint16_t") => CType::UInt16,
            Some("int32_t") => CType::Int32,
            Some("uint32_t") => CType::UInt32,
            Some("int64_t") => CType::Int64,
            Some("uint64_t") => CType::UInt64,
            Some("size_t") => CType::SizeT,
            Some("ssize_t" | "ptrdiff_t") => CType::SSizeT,
            Some("intptr_t") => CType::SSizeT,
            Some("uintptr_t") => CType::SizeT,
            Some(other) => CType::Named(other.to_string()),
            None => return None,
        };

        Some((ty, is_const))
    }

    fn parse_pointer_layers(&mut self, (mut ty, mut pointee_const): (CType, bool)) -> CType {
        while self.eat(&TokenKind::Star) {
            ty = CType::Pointer {
                pointee: Box::new(ty),
                is_const: pointee_const,
            };
            // Qualifiers after `*` apply to the pointer itself (`T * const p`),
            // and become pointee constness only for any subsequent `*`.
            pointee_const = false;
            loop {
                self.skip_attributes();
                if self.eat_ident("const") || self.eat_ident("__const") {
                    pointee_const = true;
                } else if self.eat_ident("volatile") {
                    // ignore
                } else {
                    break;
                }
            }
        }
        ty
    }

    fn parse_array_suffix(&mut self, mut ty: CType) -> CType {
        while self.eat(&TokenKind::LBracket) {
            if let Some(len) = self.parse_const_int_expr()
                && len >= 0
            {
                ty = CType::Array {
                    elem: Box::new(ty),
                    len: len as usize,
                };
            }
            self.eat(&TokenKind::RBracket);
        }
        ty
    }

    /// Parses simple integer constant expressions used in enum values and array bounds.
    fn parse_const_int_expr(&mut self) -> Option<i128> {
        let mut lhs = self.parse_const_shift()?;
        loop {
            if self.eat(&TokenKind::Pipe) {
                let rhs = self.parse_const_shift()?;
                lhs |= rhs;
            } else if self.eat(&TokenKind::Amp) {
                let rhs = self.parse_const_shift()?;
                lhs &= rhs;
            } else if self.eat(&TokenKind::Plus) {
                let rhs = self.parse_const_shift()?;
                lhs = lhs.saturating_add(rhs);
            } else if self.eat(&TokenKind::Minus) {
                let rhs = self.parse_const_shift()?;
                lhs = lhs.saturating_sub(rhs);
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_const_shift(&mut self) -> Option<i128> {
        let mut lhs = self.parse_const_unary()?;
        loop {
            if self.eat(&TokenKind::Shl) {
                let rhs = self.parse_const_unary()?;
                lhs = lhs.wrapping_shl(rhs as u32);
            } else if self.eat(&TokenKind::Shr) {
                let rhs = self.parse_const_unary()?;
                lhs = lhs.wrapping_shr(rhs as u32);
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_const_unary(&mut self) -> Option<i128> {
        if self.eat(&TokenKind::Minus) {
            return self.parse_const_unary().map(|v| -v);
        }
        if self.eat(&TokenKind::Plus) {
            return self.parse_const_unary();
        }
        if self.eat(&TokenKind::Tilde) {
            return self.parse_const_unary().map(|v| !v);
        }
        if self.eat(&TokenKind::LParen) {
            let v = self.parse_const_int_expr();
            self.eat(&TokenKind::RParen);
            return v;
        }
        match self.peek().kind.clone() {
            TokenKind::IntLit(v) => {
                self.advance();
                Some(v)
            }
            TokenKind::Ident(name) => {
                self.advance();
                // Resolve previously defined `#define` integer constants (e.g. `uint8_t buf[BUF_LEN];`).
                self.module.constants.iter().find_map(|c| {
                    if c.name == name
                        && let CConstValue::Int(v) = c.value
                    {
                        Some(v)
                    } else {
                        None
                    }
                })
            }
            _ => None,
        }
    }
}
