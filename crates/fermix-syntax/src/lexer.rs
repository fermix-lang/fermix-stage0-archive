//! Hand-written UTF-8 lexer for Fermix v0.1 with exact byte spans.

use crate::diag::Diagnostic;
use crate::span::Span;
use crate::token::{Token, TokenKind};

/// Output of lexing a source string.
#[derive(Debug, Clone)]
pub struct LexResult {
    pub tokens: Vec<Token>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Lexes a Fermix source buffer into a token stream (terminated by [`TokenKind::Eof`])
/// and any lexical diagnostics.
pub fn lex(source: &str) -> LexResult {
    let mut lexer = Lexer::new(source);
    lexer.run();
    LexResult {
        tokens: lexer.tokens,
        diagnostics: lexer.diagnostics,
    }
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    tokens: Vec<Token>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            tokens: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    fn run(&mut self) {
        while self.pos < self.bytes.len() {
            self.skip_whitespace_and_comments();
            if self.pos >= self.bytes.len() {
                break;
            }
            let start = self.pos;
            let b = self.bytes[self.pos];

            if is_ident_start(b) {
                self.lex_ident_or_keyword(start);
            } else if b.is_ascii_digit() {
                self.lex_number(start);
            } else if b == b'"' {
                self.lex_string(start);
            } else if b == b'\'' {
                self.lex_char(start);
            } else {
                self.lex_punct_or_unknown(start);
            }
        }

        self.tokens
            .push(Token::new(TokenKind::Eof, Span::point(self.src.len())));
    }

    #[inline]
    fn peek_byte(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn peek_byte_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    #[inline]
    fn advance_byte(&mut self) -> Option<u8> {
        let b = self.peek_byte()?;
        self.pos += 1;
        Some(b)
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek_byte() {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }

            if self.peek_byte() == Some(b'/') && self.peek_byte_at(1) == Some(b'/') {
                self.pos += 2;
                while let Some(b) = self.peek_byte() {
                    if b == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }

            if self.peek_byte() == Some(b'/') && self.peek_byte_at(1) == Some(b'*') {
                let comment_start = self.pos;
                self.pos += 2;
                let mut depth = 1usize;
                while self.pos < self.bytes.len() && depth > 0 {
                    if self.peek_byte() == Some(b'/') && self.peek_byte_at(1) == Some(b'*') {
                        depth += 1;
                        self.pos += 2;
                    } else if self.peek_byte() == Some(b'*') && self.peek_byte_at(1) == Some(b'/') {
                        depth -= 1;
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                    }
                }
                if depth > 0 {
                    self.diagnostics.push(Diagnostic::error(
                        "E0001",
                        "unterminated block comment",
                        Span::new(comment_start, self.pos),
                    ));
                }
                continue;
            }

            break;
        }
    }

    fn lex_ident_or_keyword(&mut self, start: usize) {
        while let Some(b) = self.peek_byte() {
            if is_ident_continue(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        let kind =
            TokenKind::from_keyword(text).unwrap_or_else(|| TokenKind::Ident(text.to_owned()));
        self.tokens
            .push(Token::new(kind, Span::new(start, self.pos)));
    }

    fn lex_number(&mut self, start: usize) {
        if self.peek_byte() == Some(b'0') {
            match self.peek_byte_at(1) {
                Some(b'x' | b'X') => {
                    self.pos += 2;
                    let digit_start = self.pos;
                    while let Some(b) = self.peek_byte() {
                        if b.is_ascii_hexdigit() || b == b'_' {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    if self.pos == digit_start {
                        self.diagnostics.push(Diagnostic::error(
                            "E0006",
                            "expected hexadecimal digits after `0x`",
                            Span::new(start, self.pos),
                        ));
                    }
                    self.consume_ident_suffix();
                    let text = self.src[start..self.pos].to_owned();
                    self.tokens.push(Token::new(
                        TokenKind::IntLit(text),
                        Span::new(start, self.pos),
                    ));
                    return;
                }
                Some(b'b' | b'B') => {
                    self.pos += 2;
                    let digit_start = self.pos;
                    while let Some(b) = self.peek_byte() {
                        if matches!(b, b'0' | b'1' | b'_') {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    if self.pos == digit_start {
                        self.diagnostics.push(Diagnostic::error(
                            "E0006",
                            "expected binary digits after `0b`",
                            Span::new(start, self.pos),
                        ));
                    }
                    self.consume_ident_suffix();
                    let text = self.src[start..self.pos].to_owned();
                    self.tokens.push(Token::new(
                        TokenKind::IntLit(text),
                        Span::new(start, self.pos),
                    ));
                    return;
                }
                Some(b'o' | b'O') => {
                    self.pos += 2;
                    let digit_start = self.pos;
                    while let Some(b) = self.peek_byte() {
                        if matches!(b, b'0'..=b'7' | b'_') {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    if self.pos == digit_start {
                        self.diagnostics.push(Diagnostic::error(
                            "E0006",
                            "expected octal digits after `0o`",
                            Span::new(start, self.pos),
                        ));
                    }
                    self.consume_ident_suffix();
                    let text = self.src[start..self.pos].to_owned();
                    self.tokens.push(Token::new(
                        TokenKind::IntLit(text),
                        Span::new(start, self.pos),
                    ));
                    return;
                }
                _ => {}
            }
        }

        let mut is_float = false;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_digit() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }

        // Only treat `.` as decimal point when immediately followed by an ASCII digit
        // so `0..10` and `1.to_f64()` remain unambiguous.
        if self.peek_byte() == Some(b'.')
            && self.peek_byte_at(1).is_some_and(|b| b.is_ascii_digit())
        {
            is_float = true;
            self.pos += 1; // consume '.'
            while let Some(b) = self.peek_byte() {
                if b.is_ascii_digit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        if matches!(self.peek_byte(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek_byte(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while let Some(b) = self.peek_byte() {
                if b.is_ascii_digit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.pos == exp_start {
                self.diagnostics.push(Diagnostic::error(
                    "E0006",
                    "expected exponent digits in floating-point literal",
                    Span::new(start, self.pos),
                ));
            }
        }

        self.consume_ident_suffix();
        let text = self.src[start..self.pos].to_owned();
        let kind = if is_float {
            TokenKind::FloatLit(text)
        } else {
            TokenKind::IntLit(text)
        };
        self.tokens
            .push(Token::new(kind, Span::new(start, self.pos)));
    }

    fn consume_ident_suffix(&mut self) {
        if self.peek_byte().is_some_and(is_ident_start) {
            while let Some(b) = self.peek_byte() {
                if is_ident_continue(b) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
    }

    fn lex_string(&mut self, start: usize) {
        self.pos += 1; // consume opening '"'
        let mut value = String::new();
        let mut closed = false;

        while let Some(ch) = self.advance_char() {
            match ch {
                '"' => {
                    closed = true;
                    break;
                }
                '\n' => {
                    self.diagnostics.push(Diagnostic::error(
                        "E0002",
                        "unterminated string literal",
                        Span::new(start, self.pos),
                    ));
                    closed = true;
                    break;
                }
                '\\' => {
                    if let Some(escaped) = self.lex_escape(start) {
                        value.push(escaped);
                    }
                }
                c => value.push(c),
            }
        }

        if !closed {
            self.diagnostics.push(Diagnostic::error(
                "E0002",
                "unterminated string literal",
                Span::new(start, self.pos),
            ));
        }

        self.tokens.push(Token::new(
            TokenKind::StringLit(value),
            Span::new(start, self.pos),
        ));
    }

    fn lex_char(&mut self, start: usize) {
        self.pos += 1; // consume opening '\''
        let ch = match self.advance_char() {
            Some('\\') => self.lex_escape(start).unwrap_or('\0'),
            Some('\'') => {
                self.diagnostics.push(Diagnostic::error(
                    "E0004",
                    "empty character literal",
                    Span::new(start, self.pos),
                ));
                self.tokens.push(Token::new(
                    TokenKind::CharLit('\0'),
                    Span::new(start, self.pos),
                ));
                return;
            }
            Some('\n') | None => {
                self.diagnostics.push(Diagnostic::error(
                    "E0004",
                    "unterminated character literal",
                    Span::new(start, self.pos),
                ));
                self.tokens
                    .push(Token::new(TokenKind::Error, Span::new(start, self.pos)));
                return;
            }
            Some(c) => c,
        };

        if self.peek_byte() == Some(b'\'') {
            self.pos += 1;
            self.tokens.push(Token::new(
                TokenKind::CharLit(ch),
                Span::new(start, self.pos),
            ));
        } else {
            while let Some(c) = self.peek_char() {
                if c == '\'' {
                    self.pos += 1;
                    break;
                }
                if c == '\n' {
                    break;
                }
                self.pos += c.len_utf8();
            }
            self.diagnostics.push(Diagnostic::error(
                "E0004",
                "unterminated or multi-character literal",
                Span::new(start, self.pos),
            ));
            self.tokens.push(Token::new(
                TokenKind::CharLit(ch),
                Span::new(start, self.pos),
            ));
        }
    }

    fn lex_escape(&mut self, lit_start: usize) -> Option<char> {
        let esc_start = self.pos.saturating_sub(1);
        let Some(code) = self.advance_char() else {
            self.diagnostics.push(Diagnostic::error(
                "E0003",
                "unexpected end of file in escape sequence",
                Span::new(lit_start, self.pos),
            ));
            return None;
        };
        match code {
            '\\' => Some('\\'),
            '"' => Some('"'),
            '\'' => Some('\''),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            '0' => Some('\0'),
            'x' => {
                let hex_start = self.pos;
                for _ in 0..2 {
                    if self.peek_byte().is_some_and(|b| b.is_ascii_hexdigit()) {
                        self.pos += 1;
                    }
                }
                let hex = &self.src[hex_start..self.pos];
                if hex.len() == 2
                    && let Ok(v) = u8::from_str_radix(hex, 16)
                {
                    return Some(v as char);
                }
                self.diagnostics.push(Diagnostic::error(
                    "E0003",
                    "invalid hexadecimal escape sequence",
                    Span::new(esc_start, self.pos),
                ));
                None
            }
            'u' if self.peek_byte() == Some(b'{') => {
                self.pos += 1; // '{'
                let hex_start = self.pos;
                while self.peek_byte().is_some_and(|b| b.is_ascii_hexdigit()) {
                    self.pos += 1;
                }
                let hex = &self.src[hex_start..self.pos];
                if self.peek_byte() == Some(b'}') {
                    self.pos += 1;
                }
                if !hex.is_empty()
                    && let Ok(v) = u32::from_str_radix(hex, 16)
                    && let Some(c) = char::from_u32(v)
                {
                    return Some(c);
                }
                self.diagnostics.push(Diagnostic::error(
                    "E0003",
                    "invalid Unicode escape sequence",
                    Span::new(esc_start, self.pos),
                ));
                None
            }
            other => {
                self.diagnostics.push(Diagnostic::error(
                    "E0003",
                    format!("unknown escape sequence `\\{other}`"),
                    Span::new(esc_start, self.pos),
                ));
                None
            }
        }
    }

    fn lex_punct_or_unknown(&mut self, start: usize) {
        let b = self.advance_byte().expect("checked non-empty");
        let kind = match b {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b',' => TokenKind::Comma,
            b';' => TokenKind::Semi,
            b'?' => TokenKind::Question,
            b'@' => TokenKind::At,
            b'~' => TokenKind::Tilde,
            b':' => TokenKind::Colon,
            b'.' => {
                if self.peek_byte() == Some(b'.') {
                    self.pos += 1;
                    if self.peek_byte() == Some(b'=') {
                        self.pos += 1;
                        TokenKind::DotDotEq
                    } else {
                        TokenKind::DotDot
                    }
                } else {
                    TokenKind::Dot
                }
            }
            b'+' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::PlusEq
                } else {
                    TokenKind::Plus
                }
            }
            b'-' => {
                if self.peek_byte() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::Arrow
                } else if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::MinusEq
                } else {
                    TokenKind::Minus
                }
            }
            b'*' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::StarEq
                } else {
                    TokenKind::Star
                }
            }
            b'/' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::SlashEq
                } else {
                    TokenKind::Slash
                }
            }
            b'%' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::PercentEq
                } else {
                    TokenKind::Percent
                }
            }
            b'!' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            b'&' => {
                if self.peek_byte() == Some(b'&') {
                    self.pos += 1;
                    TokenKind::AmpAmp
                } else if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::AmpEq
                } else {
                    TokenKind::Amp
                }
            }
            b'|' => {
                if self.peek_byte() == Some(b'|') {
                    self.pos += 1;
                    TokenKind::PipePipe
                } else if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::PipeEq
                } else {
                    TokenKind::Pipe
                }
            }
            b'^' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::CaretEq
                } else {
                    TokenKind::Caret
                }
            }
            b'=' => {
                if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::EqEq
                } else if self.peek_byte() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::FatArrow
                } else {
                    TokenKind::Eq
                }
            }
            b'<' => {
                if self.peek_byte() == Some(b'<') {
                    self.pos += 1;
                    if self.peek_byte() == Some(b'=') {
                        self.pos += 1;
                        TokenKind::ShlEq
                    } else {
                        TokenKind::Shl
                    }
                } else if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::LtEq
                } else {
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.peek_byte() == Some(b'>') {
                    self.pos += 1;
                    if self.peek_byte() == Some(b'=') {
                        self.pos += 1;
                        TokenKind::ShrEq
                    } else {
                        TokenKind::Shr
                    }
                } else if self.peek_byte() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::GtEq
                } else {
                    TokenKind::Gt
                }
            }
            _ => {
                // Rewind 1 byte so we advance by the full UTF-8 character cleanly.
                self.pos = start;
                let ch = self.advance_char().unwrap_or('\u{FFFD}');
                self.diagnostics.push(Diagnostic::error(
                    "E0005",
                    format!("unexpected character `{ch}`"),
                    Span::new(start, self.pos),
                ));
                TokenKind::Error
            }
        };

        self.tokens
            .push(Token::new(kind, Span::new(start, self.pos)));
    }
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
