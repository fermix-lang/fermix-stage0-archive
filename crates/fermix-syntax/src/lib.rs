//! `fermix-syntax` — Zero-dependency lexer, recursive-descent parser, AST, and diagnostics
//! for the Fermix v0.1 systems programming language.

pub mod ast;
pub mod diag;
pub mod lexer;
pub mod parser;
pub mod span;
pub mod token;

pub use diag::{Diagnostic, Label, Severity, render_diagnostics_human, render_diagnostics_json};
pub use lexer::{LexResult, lex};
pub use parser::{ParseResult, parse, parse_named};
pub use span::{LineCol, SourceFile, Span};
pub use token::{Token, TokenKind};
