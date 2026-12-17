//! Hand-written recursive-descent & Pratt parser for Fermix v0.1 with error recovery.

use crate::ast::*;
use crate::diag::Diagnostic;
use crate::lexer::lex;
use crate::span::{SourceFile, Span};
use crate::token::{Token, TokenKind};

/// Complete result of lexing and parsing a Fermix source file.
#[derive(Debug, Clone)]
pub struct ParseResult {
    pub source: SourceFile,
    pub module: ModuleFile,
    pub diagnostics: Vec<Diagnostic>,
}

impl ParseResult {
    /// Returns `true` if parsing produced any error diagnostics.
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == crate::diag::Severity::Error)
    }

    /// Renders all diagnostics in human-readable form.
    pub fn render_diagnostics_human(&self) -> String {
        crate::diag::render_diagnostics_human(&self.source, &self.diagnostics)
    }

    /// Renders all diagnostics in deterministic JSON form.
    pub fn render_diagnostics_json(&self) -> String {
        crate::diag::render_diagnostics_json(&self.source, &self.diagnostics)
    }
}

/// Parses a Fermix source string using `"<input>"` as the file name.
pub fn parse(source: &str) -> ParseResult {
    parse_named("<input>", source)
}

/// Parses a Fermix source string with an explicit file name for diagnostics.
pub fn parse_named(file_name: impl Into<String>, source: &str) -> ParseResult {
    let source_file = SourceFile::new(file_name, source);
    let lexed = lex(source_file.source());
    let mut parser = Parser::new(lexed.tokens, lexed.diagnostics);
    let module = parser.parse_module_file();
    ParseResult {
        source: source_file,
        module,
        diagnostics: parser.diagnostics,
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    diagnostics: Vec<Diagnostic>,
}

impl Parser {
    fn new(tokens: Vec<Token>, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            tokens,
            pos: 0,
            diagnostics,
        }
    }

    // -------------------------------------------------------------------------
    // Token cursor helpers
    // -------------------------------------------------------------------------

    #[inline]
    fn current(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token always present"))
    }

    #[inline]
    fn current_kind(&self) -> &TokenKind {
        &self.current().kind
    }

    #[inline]
    fn current_span(&self) -> Span {
        self.current().span
    }

    #[inline]
    fn peek_kind(&self, offset: usize) -> Option<&TokenKind> {
        self.tokens.get(self.pos + offset).map(|t| &t.kind)
    }

    #[inline]
    fn prev_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            self.current_span()
        }
    }

    #[inline]
    fn at(&self, kind: &TokenKind) -> bool {
        self.current_kind() == kind
    }

    #[inline]
    fn at_eof(&self) -> bool {
        matches!(self.current_kind(), TokenKind::Eof)
    }

    fn advance(&mut self) -> Token {
        let tok = self.current().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, kind: &TokenKind) -> Option<Token> {
        if self.at(kind) {
            Some(self.advance())
        } else {
            None
        }
    }

    fn expect(&mut self, expected: &TokenKind, code: &'static str) -> Option<Token> {
        if self.at(expected) {
            Some(self.advance())
        } else {
            let found = self.current_kind().describe();
            let span = self.current_span();
            self.error(
                code,
                format!("expected {}, found {}", expected.describe(), found),
                span,
            );
            None
        }
    }

    fn expect_ident(&mut self, what: &str) -> Option<Ident> {
        match self.current_kind().clone() {
            TokenKind::Ident(name) => {
                let span = self.advance().span;
                Some(Ident::new(name, span))
            }
            _ => {
                let found = self.current_kind().describe();
                let span = self.current_span();
                self.error("E0102", format!("expected {what}, found {found}"), span);
                None
            }
        }
    }

    fn expect_string(&mut self, what: &str) -> Option<StringLit> {
        match self.current_kind().clone() {
            TokenKind::StringLit(value) => {
                let span = self.advance().span;
                Some(StringLit { value, span })
            }
            _ => {
                let found = self.current_kind().describe();
                let span = self.current_span();
                self.error("E0103", format!("expected {what}, found {found}"), span);
                None
            }
        }
    }

    fn error(&mut self, code: &'static str, message: impl Into<String>, span: Span) {
        self.diagnostics
            .push(Diagnostic::error(code, message, span));
    }

    fn synchronize_item(&mut self) {
        while !self.at_eof() {
            if matches!(
                self.current_kind(),
                TokenKind::KwFn
                    | TokenKind::KwSubscript
                    | TokenKind::KwStruct
                    | TokenKind::KwFrozen
                    | TokenKind::KwResilient
                    | TokenKind::KwEnum
                    | TokenKind::KwInterface
                    | TokenKind::KwImpl
                    | TokenKind::KwType
                    | TokenKind::KwConst
                    | TokenKind::KwPub
                    | TokenKind::KwExport
                    | TokenKind::KwExtern
                    | TokenKind::KwComptime
                    | TokenKind::KwImport
                    | TokenKind::At
                    | TokenKind::RBrace
            ) {
                return;
            }
            self.advance();
        }
    }

    fn synchronize_stmt(&mut self) {
        while !self.at_eof() {
            if self.eat(&TokenKind::Semi).is_some() {
                return;
            }
            if matches!(
                self.current_kind(),
                TokenKind::RBrace
                    | TokenKind::KwLet
                    | TokenKind::KwVar
                    | TokenKind::KwConst
                    | TokenKind::KwDefer
                    | TokenKind::KwReturn
                    | TokenKind::KwYield
                    | TokenKind::KwFail
                    | TokenKind::KwIf
                    | TokenKind::KwWhile
                    | TokenKind::KwFor
                    | TokenKind::KwLoop
                    | TokenKind::KwMatch
                    | TokenKind::KwWith
                    | TokenKind::KwFn
                    | TokenKind::KwStruct
                    | TokenKind::KwEnum
                    | TokenKind::KwInterface
                    | TokenKind::KwImpl
            ) {
                return;
            }
            self.advance();
        }
    }

    // -------------------------------------------------------------------------
    // Top-level file, module, imports, items
    // -------------------------------------------------------------------------

    fn parse_module_file(&mut self) -> ModuleFile {
        let start = self.current_span().start;

        let module_decl = if self.at(&TokenKind::KwModule)
            || (self.at(&TokenKind::KwExport) && self.peek_kind(1) == Some(&TokenKind::KwModule))
        {
            Some(self.parse_module_decl())
        } else {
            None
        };

        let mut imports = Vec::new();
        while self.at(&TokenKind::KwImport) {
            imports.push(self.parse_import_decl());
        }

        let mut items = Vec::new();
        while !self.at_eof() {
            let before = self.pos;
            if let Some(item) = self.parse_item() {
                items.push(item);
            } else {
                self.synchronize_item();
                if self.pos == before && !self.at_eof() {
                    self.advance();
                }
            }
        }

        let end = self.prev_span().end.max(start);
        ModuleFile {
            module_decl,
            imports,
            items,
            span: Span::new(start, end),
        }
    }

    fn parse_module_decl(&mut self) -> ModuleDecl {
        let start = self.current_span().start;
        let is_export = self.eat(&TokenKind::KwExport).is_some();
        let _ = self.expect(&TokenKind::KwModule, "E0104");

        let mut path = Vec::new();
        if let Some(first) = self.expect_ident("module name") {
            path.push(first);
            while self.eat(&TokenKind::Dot).is_some() {
                if let Some(seg) = self.expect_ident("module path segment") {
                    path.push(seg);
                } else {
                    break;
                }
            }
        }

        let abi = if self.eat(&TokenKind::KwAbi).is_some() {
            let _ = self.expect(&TokenKind::LParen, "E0105");
            let lit = self.expect_string("ABI version string");
            let _ = self.expect(&TokenKind::RParen, "E0105");
            lit
        } else {
            None
        };

        if self.expect(&TokenKind::Semi, "E0101").is_none() {
            self.synchronize_item();
        }

        ModuleDecl {
            is_export,
            path,
            abi,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_import_decl(&mut self) -> ImportDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwImport, "E0106");

        let mut path = Vec::new();
        let mut file_path = None;
        let mut items = None;

        if matches!(self.current_kind(), TokenKind::StringLit(_)) {
            file_path = self.expect_string("import file path");
        } else if let Some(first) = self.expect_ident("import path") {
            path.push(first);
            while self.eat(&TokenKind::Dot).is_some() {
                if self.eat(&TokenKind::LBrace).is_some() {
                    let mut group = Vec::new();
                    while !self.at(&TokenKind::RBrace) && !self.at_eof() {
                        let item_start = self.current_span().start;
                        let Some(name) = self.expect_ident("imported symbol") else {
                            break;
                        };
                        let alias = if self.eat(&TokenKind::KwAs).is_some() {
                            self.expect_ident("import alias")
                        } else {
                            None
                        };
                        let item_end = self.prev_span().end;
                        group.push(ImportItem {
                            name,
                            alias,
                            span: Span::new(item_start, item_end),
                        });
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let _ = self.expect(&TokenKind::RBrace, "E0106");
                    items = Some(group);
                    break;
                } else if let Some(seg) = self.expect_ident("import path segment") {
                    path.push(seg);
                } else {
                    break;
                }
            }
        }

        if self.expect(&TokenKind::Semi, "E0101").is_none() {
            self.synchronize_item();
        }

        ImportDecl {
            path,
            file_path,
            items,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_attributes(&mut self) -> Vec<Attribute> {
        let mut attrs = Vec::new();
        while self.at(&TokenKind::At) {
            let start = self.advance().span.start;
            let Some(name) = self.expect_ident("attribute name") else {
                break;
            };
            let mut args = Vec::new();
            if self.eat(&TokenKind::LParen).is_some() {
                while !self.at(&TokenKind::RParen) && !self.at_eof() {
                    args.push(self.parse_expr());
                    if self.eat(&TokenKind::Comma).is_none() {
                        break;
                    }
                }
                let _ = self.expect(&TokenKind::RParen, "E0107");
            }
            attrs.push(Attribute {
                name,
                args,
                span: Span::new(start, self.prev_span().end),
            });
        }
        attrs
    }

    fn parse_visibility(&mut self) -> Visibility {
        if let Some(tok) = self.eat(&TokenKind::KwPub) {
            Visibility::Pub(tok.span)
        } else if let Some(tok) = self.eat(&TokenKind::KwExport) {
            let start = tok.span.start;
            let abi = if self.eat(&TokenKind::KwAbi).is_some() {
                let _ = self.expect(&TokenKind::LParen, "E0105");
                let lit = self.expect_string("ABI string");
                let _ = self.expect(&TokenKind::RParen, "E0105");
                lit
            } else if matches!(self.current_kind(), TokenKind::StringLit(_)) {
                self.expect_string("ABI string")
            } else {
                None
            };
            Visibility::Export {
                abi,
                span: Span::new(start, self.prev_span().end),
            }
        } else {
            Visibility::Private
        }
    }

    fn parse_item(&mut self) -> Option<Item> {
        let start = self.current_span().start;
        let mut attrs = self.parse_attributes();
        let vis = self.parse_visibility();

        let kind = match self.current_kind() {
            TokenKind::KwExtern => {
                let ext_tok = self.advance();
                let abi = self.expect_string("ABI string (e.g. \"C\")");
                let abi_val = abi
                    .as_ref()
                    .map(|lit| lit.value.clone())
                    .unwrap_or_else(|| "C".to_string());
                let abi_span = abi.as_ref().map(|lit| lit.span).unwrap_or(ext_tok.span);
                attrs.push(Attribute {
                    name: Ident::new("extern", ext_tok.span),
                    args: vec![Expr::new(
                        ExprKind::Literal(Literal::String(abi_val)),
                        abi_span,
                    )],
                    span: Span::new(ext_tok.span.start, abi_span.end),
                });
                let fn_decl = self.parse_fn_decl(false);
                if let Some(body) = &fn_decl.body {
                    self.error(
                        "E0113",
                        "extern function declarations cannot have a body; terminate with `;`",
                        body.span,
                    );
                }
                ItemKind::Fn(fn_decl)
            }
            TokenKind::KwFn => ItemKind::Fn(self.parse_fn_decl(false)),
            TokenKind::KwComptime => match self.peek_kind(1) {
                Some(TokenKind::KwFn) => {
                    self.advance();
                    ItemKind::Fn(self.parse_fn_decl(true))
                }
                Some(TokenKind::KwConst) => {
                    self.advance();
                    ItemKind::Const(self.parse_const_decl(true))
                }
                Some(TokenKind::KwType) => {
                    self.advance();
                    ItemKind::TypeAlias(self.parse_type_alias_decl(true))
                }
                Some(TokenKind::LBrace) => {
                    self.advance();
                    ItemKind::ComptimeBlock(self.parse_block())
                }
                _ => {
                    let span = self.current_span();
                    self.error(
                        "E0110",
                        "expected `fn`, `const`, `type`, or `{` after `comptime`",
                        span,
                    );
                    return None;
                }
            },
            TokenKind::KwFrozen => {
                self.advance();
                match self.current_kind() {
                    TokenKind::KwStruct => {
                        ItemKind::Struct(self.parse_struct_decl(LayoutModifier::Frozen))
                    }
                    TokenKind::KwEnum => {
                        ItemKind::Enum(self.parse_enum_decl(LayoutModifier::Frozen))
                    }
                    _ => {
                        let span = self.current_span();
                        self.error("E0111", "expected `struct` or `enum` after `frozen`", span);
                        return None;
                    }
                }
            }
            TokenKind::KwResilient => {
                self.advance();
                match self.current_kind() {
                    TokenKind::KwStruct => {
                        ItemKind::Struct(self.parse_struct_decl(LayoutModifier::Resilient))
                    }
                    TokenKind::KwEnum => {
                        ItemKind::Enum(self.parse_enum_decl(LayoutModifier::Resilient))
                    }
                    _ => {
                        let span = self.current_span();
                        self.error(
                            "E0111",
                            "expected `struct` or `enum` after `resilient`",
                            span,
                        );
                        return None;
                    }
                }
            }
            TokenKind::KwStruct => {
                ItemKind::Struct(self.parse_struct_decl(LayoutModifier::Default))
            }
            TokenKind::KwSubscript => ItemKind::Subscript(self.parse_subscript_decl()),
            TokenKind::KwEnum => ItemKind::Enum(self.parse_enum_decl(LayoutModifier::Default)),
            TokenKind::KwInterface => ItemKind::Interface(self.parse_interface_decl()),
            TokenKind::KwImpl => ItemKind::Impl(self.parse_impl_decl()),
            TokenKind::KwType => ItemKind::TypeAlias(self.parse_type_alias_decl(false)),
            TokenKind::KwConst => ItemKind::Const(self.parse_const_decl(false)),
            _ => {
                let found = self.current_kind().describe();
                let span = self.current_span();
                self.error(
                    "E0100",
                    format!("expected item declaration, found {found}"),
                    span,
                );
                return None;
            }
        };

        Some(Item {
            attrs,
            vis,
            kind,
            span: Span::new(start, self.prev_span().end),
        })
    }

    // -------------------------------------------------------------------------
    // Declarations
    // -------------------------------------------------------------------------

    fn parse_fn_decl(&mut self, is_comptime: bool) -> FnDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwFn, "E0112");
        let name = self
            .expect_ident("function name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));

        let generics = self.parse_optional_generic_params();
        let params = self.parse_param_list();

        let ret_type = if self.eat(&TokenKind::Arrow).is_some() {
            Some(self.parse_type_expr())
        } else {
            None
        };

        let error_type = if self.eat(&TokenKind::Bang).is_some() {
            Some(self.parse_type_expr())
        } else {
            None
        };

        let using_clause = self.parse_optional_using_clause();
        let where_clause = self.parse_optional_where_clause();

        let body = if self.at(&TokenKind::LBrace) {
            Some(self.parse_block())
        } else if self.eat(&TokenKind::Semi).is_some() {
            None
        } else {
            let span = self.current_span();
            self.error(
                "E0113",
                "expected `{` or `;` after function signature",
                span,
            );
            None
        };

        FnDecl {
            is_comptime,
            name,
            generics,
            params,
            ret_type,
            error_type,
            using_clause,
            where_clause,
            body,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_subscript_decl(&mut self) -> SubscriptDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwSubscript, "E0112");
        let name = self
            .expect_ident("subscript name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));

        let generics = self.parse_optional_generic_params();
        let params = self.parse_param_list();

        let _ = self.expect(&TokenKind::Arrow, "E0118");
        let yield_mode = if self.eat(&TokenKind::KwInout).is_some() {
            ParamMode::Inout
        } else {
            let _ = self.eat(&TokenKind::KwLet);
            ParamMode::Let
        };
        let yield_type = self.parse_type_expr();

        let using_clause = self.parse_optional_using_clause();
        let where_clause = self.parse_optional_where_clause();

        let body = if self.at(&TokenKind::LBrace) {
            Some(self.parse_block())
        } else {
            let _ = self.expect(&TokenKind::Semi, "E0101");
            None
        };

        SubscriptDecl {
            name,
            generics,
            params,
            yield_mode,
            yield_type,
            using_clause,
            where_clause,
            body,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_optional_generic_params(&mut self) -> Vec<GenericParam> {
        let mut params = Vec::new();
        if self.eat(&TokenKind::LBracket).is_none() {
            return params;
        }
        while !self.at(&TokenKind::RBracket) && !self.at_eof() {
            let start = self.current_span().start;
            let is_comptime = self.eat(&TokenKind::KwComptime).is_some();
            let Some(name) = self.expect_ident("generic parameter name") else {
                break;
            };
            let ty = if self.eat(&TokenKind::Colon).is_some() {
                Some(self.parse_type_expr())
            } else {
                None
            };
            params.push(GenericParam {
                is_comptime,
                name,
                ty,
                span: Span::new(start, self.prev_span().end),
            });
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect(&TokenKind::RBracket, "E0114");
        params
    }

    fn parse_param_list(&mut self) -> Vec<Param> {
        let mut params = Vec::new();
        if self.expect(&TokenKind::LParen, "E0115").is_none() {
            return params;
        }
        while !self.at(&TokenKind::RParen) && !self.at_eof() {
            let start = self.current_span().start;
            let mode = self.parse_param_mode();
            let Some(name) = self.expect_ident("parameter name") else {
                while !self.at(&TokenKind::Comma) && !self.at(&TokenKind::RParen) && !self.at_eof()
                {
                    self.advance();
                }
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
                continue;
            };
            let _ = self.expect(&TokenKind::Colon, "E0116");
            let ty = self.parse_type_expr();
            params.push(Param {
                mode,
                name,
                ty,
                span: Span::new(start, self.prev_span().end),
            });
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect(&TokenKind::RParen, "E0115");
        params
    }

    fn parse_param_mode(&mut self) -> ParamMode {
        if self.eat(&TokenKind::KwLet).is_some() {
            ParamMode::Let
        } else if self.eat(&TokenKind::KwInout).is_some() {
            ParamMode::Inout
        } else if self.eat(&TokenKind::KwSink).is_some() {
            ParamMode::Sink
        } else if self.eat(&TokenKind::KwComptime).is_some() {
            ParamMode::Comptime
        } else {
            ParamMode::Let
        }
    }

    fn parse_optional_using_clause(&mut self) -> Vec<CapabilityParam> {
        let mut caps = Vec::new();
        if self.eat(&TokenKind::KwUsing).is_none() {
            return caps;
        }
        if self.expect(&TokenKind::LParen, "E0117").is_none() {
            return caps;
        }
        while !self.at(&TokenKind::RParen) && !self.at_eof() {
            let start = self.current_span().start;
            let mode = if self.eat(&TokenKind::KwInout).is_some() {
                ParamMode::Inout
            } else {
                let _ = self.eat(&TokenKind::KwLet);
                ParamMode::Let
            };

            let (name, ty) = if matches!(self.current_kind(), TokenKind::Ident(_))
                && self.peek_kind(1) == Some(&TokenKind::Colon)
            {
                let ident = self.expect_ident("capability name");
                let _ = self.advance(); // ':'
                let ty = self.parse_type_expr();
                (ident, ty)
            } else {
                (None, self.parse_type_expr())
            };

            caps.push(CapabilityParam {
                mode,
                name,
                ty,
                span: Span::new(start, self.prev_span().end),
            });

            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect(&TokenKind::RParen, "E0117");
        caps
    }

    fn parse_optional_where_clause(&mut self) -> Vec<WherePredicate> {
        let mut preds = Vec::new();
        if self.eat(&TokenKind::KwWhere).is_none() {
            return preds;
        }

        loop {
            if self.at(&TokenKind::LBrace) || self.at(&TokenKind::Semi) || self.at_eof() {
                break;
            }
            let start = self.current_span().start;
            if self.eat(&TokenKind::KwStatic).is_some() {
                if self.eat(&TokenKind::KwRequires).is_some() {
                    let expr = self.parse_expr();
                    preds.push(WherePredicate::StaticRequires {
                        span: Span::new(start, expr.span.end),
                        expr,
                    });
                } else if self.eat(&TokenKind::KwEnsures).is_some() {
                    let expr = self.parse_expr();
                    preds.push(WherePredicate::StaticEnsures {
                        span: Span::new(start, expr.span.end),
                        expr,
                    });
                } else {
                    let span = self.current_span();
                    self.error(
                        "E0119",
                        "expected `requires` or `ensures` after `static` in `where` clause",
                        span,
                    );
                }
            } else if self.eat(&TokenKind::KwRequires).is_some() {
                let expr = self.parse_expr();
                preds.push(WherePredicate::Requires {
                    span: Span::new(start, expr.span.end),
                    expr,
                });
            } else if self.eat(&TokenKind::KwEnsures).is_some() {
                let expr = self.parse_expr();
                preds.push(WherePredicate::Ensures {
                    span: Span::new(start, expr.span.end),
                    expr,
                });
            } else if self.eat(&TokenKind::KwInvariant).is_some() {
                let expr = self.parse_expr();
                preds.push(WherePredicate::Invariant {
                    span: Span::new(start, expr.span.end),
                    expr,
                });
            } else if let Some(bound) = self.try_parse_type_bound_predicate() {
                preds.push(bound);
            } else {
                let span = self.current_span();
                self.error(
                    "E0119",
                    "expected `requires`, `static requires`, `ensures`, `static ensures`, `invariant`, or type bound `T: Interface` in `where` clause",
                    span,
                );
                let _ = self.parse_expr();
            }

            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }

        preds
    }

    fn try_parse_type_bound_predicate(&mut self) -> Option<WherePredicate> {
        if !matches!(self.current_kind(), TokenKind::Ident(_)) {
            return None;
        }
        let saved_pos = self.pos;
        let saved_diags = self.diagnostics.len();
        let start = self.current_span().start;

        let target = self.parse_type_path();
        if self.eat(&TokenKind::Colon).is_none() {
            self.pos = saved_pos;
            self.diagnostics.truncate(saved_diags);
            return None;
        }

        let mut bounds = vec![self.parse_type_path()];
        while self.eat(&TokenKind::Plus).is_some() {
            bounds.push(self.parse_type_path());
        }

        Some(WherePredicate::TypeBound {
            target,
            bounds,
            span: Span::new(start, self.prev_span().end),
        })
    }

    fn parse_struct_decl(&mut self, layout: LayoutModifier) -> StructDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwStruct, "E0120");
        let name = self
            .expect_ident("struct name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let generics = self.parse_optional_generic_params();
        let where_clause = self.parse_optional_where_clause();
        let fields = self.parse_field_block();

        StructDecl {
            layout,
            name,
            generics,
            where_clause,
            fields,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_field_block(&mut self) -> Vec<FieldDecl> {
        let mut fields = Vec::new();
        if self.expect(&TokenKind::LBrace, "E0121").is_none() {
            return fields;
        }
        while !self.at(&TokenKind::RBrace) && !self.at_eof() {
            let f_start = self.current_span().start;
            let attrs = self.parse_attributes();
            let is_pub = self.eat(&TokenKind::KwPub).is_some();
            let Some(name) = self.expect_ident("field name") else {
                self.advance();
                continue;
            };
            let _ = self.expect(&TokenKind::Colon, "E0122");
            let ty = self.parse_type_expr();
            fields.push(FieldDecl {
                attrs,
                is_pub,
                name,
                ty,
                span: Span::new(f_start, self.prev_span().end),
            });
            let _ = self
                .eat(&TokenKind::Comma)
                .or_else(|| self.eat(&TokenKind::Semi));
        }
        let _ = self.expect(&TokenKind::RBrace, "E0121");
        fields
    }

    fn parse_enum_decl(&mut self, layout: LayoutModifier) -> EnumDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwEnum, "E0123");
        let name = self
            .expect_ident("enum name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let generics = self.parse_optional_generic_params();
        let where_clause = self.parse_optional_where_clause();

        let mut variants = Vec::new();
        if self.expect(&TokenKind::LBrace, "E0124").is_some() {
            while !self.at(&TokenKind::RBrace) && !self.at_eof() {
                let v_start = self.current_span().start;
                let attrs = self.parse_attributes();
                let Some(v_name) = self.expect_ident("enum variant name") else {
                    self.advance();
                    continue;
                };
                let payload = if self.eat(&TokenKind::LParen).is_some() {
                    let mut tys = Vec::new();
                    while !self.at(&TokenKind::RParen) && !self.at_eof() {
                        tys.push(self.parse_type_expr());
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let _ = self.expect(&TokenKind::RParen, "E0124");
                    VariantPayload::Tuple(tys)
                } else if self.at(&TokenKind::LBrace) {
                    VariantPayload::Struct(self.parse_field_block())
                } else {
                    VariantPayload::Unit
                };

                let discriminant = if self.eat(&TokenKind::Eq).is_some() {
                    Some(self.parse_expr())
                } else {
                    None
                };

                variants.push(VariantDecl {
                    attrs,
                    name: v_name,
                    payload,
                    discriminant,
                    span: Span::new(v_start, self.prev_span().end),
                });

                let _ = self.eat(&TokenKind::Comma);
            }
            let _ = self.expect(&TokenKind::RBrace, "E0124");
        }

        EnumDecl {
            layout,
            name,
            generics,
            where_clause,
            variants,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_interface_decl(&mut self) -> InterfaceDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwInterface, "E0125");
        let name = self
            .expect_ident("interface name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let generics = self.parse_optional_generic_params();

        let mut super_interfaces = Vec::new();
        if self.eat(&TokenKind::Colon).is_some() {
            super_interfaces.push(self.parse_type_path());
            while self.eat(&TokenKind::Plus).is_some() {
                super_interfaces.push(self.parse_type_path());
            }
        }

        let where_clause = self.parse_optional_where_clause();
        let mut items = Vec::new();
        if self.expect(&TokenKind::LBrace, "E0126").is_some() {
            while !self.at(&TokenKind::RBrace) && !self.at_eof() {
                let before = self.pos;
                if let Some(item) = self.parse_item() {
                    items.push(item);
                } else {
                    self.synchronize_item();
                    if self.pos == before && !self.at(&TokenKind::RBrace) && !self.at_eof() {
                        self.advance();
                    }
                }
            }
            let _ = self.expect(&TokenKind::RBrace, "E0126");
        }

        InterfaceDecl {
            name,
            generics,
            super_interfaces,
            where_clause,
            items,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_impl_decl(&mut self) -> ImplDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwImpl, "E0127");
        let generics = self.parse_optional_generic_params();
        let first_ty = self.parse_type_expr();

        let (interface, target) = if self.eat(&TokenKind::KwFor).is_some() {
            (Some(first_ty), self.parse_type_expr())
        } else {
            (None, first_ty)
        };

        let where_clause = self.parse_optional_where_clause();
        let mut items = Vec::new();
        if self.expect(&TokenKind::LBrace, "E0128").is_some() {
            while !self.at(&TokenKind::RBrace) && !self.at_eof() {
                let before = self.pos;
                if let Some(item) = self.parse_item() {
                    items.push(item);
                } else {
                    self.synchronize_item();
                    if self.pos == before && !self.at(&TokenKind::RBrace) && !self.at_eof() {
                        self.advance();
                    }
                }
            }
            let _ = self.expect(&TokenKind::RBrace, "E0128");
        }

        ImplDecl {
            generics,
            interface,
            target,
            where_clause,
            items,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_type_alias_decl(&mut self, is_comptime: bool) -> TypeAliasDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwType, "E0129");
        let name = self
            .expect_ident("type alias name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let generics = self.parse_optional_generic_params();
        let ty = if self.eat(&TokenKind::Eq).is_some() {
            Some(self.parse_type_expr())
        } else {
            None
        };
        if self.expect(&TokenKind::Semi, "E0101").is_none() {
            self.synchronize_item();
        }
        TypeAliasDecl {
            is_comptime,
            name,
            generics,
            ty,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_const_decl(&mut self, is_comptime: bool) -> ConstDecl {
        let start = self.current_span().start;
        let _ = self.expect(&TokenKind::KwConst, "E0130");
        let name = self
            .expect_ident("constant name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let _ = self.expect(&TokenKind::Colon, "E0130");
        let ty = self.parse_type_expr();
        let _ = self.expect(&TokenKind::Eq, "E0130");
        let value = self.parse_expr();
        if self.expect(&TokenKind::Semi, "E0101").is_none() {
            self.synchronize_stmt();
        }
        ConstDecl {
            is_comptime,
            name,
            ty,
            value,
            span: Span::new(start, self.prev_span().end),
        }
    }

    // -------------------------------------------------------------------------
    // Types
    // -------------------------------------------------------------------------

    fn parse_type_expr(&mut self) -> TypeExpr {
        let start = self.current_span().start;
        match self.current_kind() {
            TokenKind::Star => {
                self.advance();
                let is_mut = self.eat(&TokenKind::KwVar).is_some();
                let target = self.parse_type_expr();
                let end = target.span.end;
                TypeExpr::new(
                    TypeKind::RawPtr {
                        is_mut,
                        target: Box::new(target),
                    },
                    Span::new(start, end),
                )
            }
            TokenKind::LBracket => {
                self.advance();
                let elem = self.parse_type_expr();
                if self.eat(&TokenKind::Semi).is_some() {
                    let len = self.parse_expr();
                    let _ = self.expect(&TokenKind::RBracket, "E0141");
                    TypeExpr::new(
                        TypeKind::Array {
                            elem: Box::new(elem),
                            len: Box::new(len),
                        },
                        Span::new(start, self.prev_span().end),
                    )
                } else {
                    let _ = self.expect(&TokenKind::RBracket, "E0141");
                    TypeExpr::new(
                        TypeKind::Slice {
                            elem: Box::new(elem),
                        },
                        Span::new(start, self.prev_span().end),
                    )
                }
            }
            TokenKind::LParen => {
                self.advance();
                if self.eat(&TokenKind::RParen).is_some() {
                    return TypeExpr::new(TypeKind::Unit, Span::new(start, self.prev_span().end));
                }
                let mut elems = Vec::new();
                while !self.at(&TokenKind::RParen) && !self.at_eof() {
                    elems.push(self.parse_type_expr());
                    if self.eat(&TokenKind::Comma).is_none() {
                        break;
                    }
                }
                let _ = self.expect(&TokenKind::RParen, "E0142");
                TypeExpr::new(
                    TypeKind::Tuple(elems),
                    Span::new(start, self.prev_span().end),
                )
            }
            TokenKind::KwFn => {
                self.advance();
                let mut params = Vec::new();
                if self.expect(&TokenKind::LParen, "E0143").is_some() {
                    while !self.at(&TokenKind::RParen) && !self.at_eof() {
                        let p_start = self.current_span().start;
                        let mode = self.parse_param_mode();
                        let ty = self.parse_type_expr();
                        params.push(FnTypeParam {
                            mode,
                            span: Span::new(p_start, ty.span.end),
                            ty,
                        });
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let _ = self.expect(&TokenKind::RParen, "E0143");
                }
                let ret_type = if self.eat(&TokenKind::Arrow).is_some() {
                    Some(Box::new(self.parse_type_expr()))
                } else {
                    None
                };
                let error_type = if self.eat(&TokenKind::Bang).is_some() {
                    Some(Box::new(self.parse_type_expr()))
                } else {
                    None
                };
                let using_clause = self.parse_optional_using_clause();
                TypeExpr::new(
                    TypeKind::Fn {
                        params,
                        ret_type,
                        error_type,
                        using_clause,
                    },
                    Span::new(start, self.prev_span().end),
                )
            }
            TokenKind::Ident(_) => {
                let path = self.parse_type_path();
                let span = path.span;
                TypeExpr::new(TypeKind::Path(path), span)
            }
            _ => {
                let found = self.current_kind().describe();
                let span = self.current_span();
                self.error("E0144", format!("expected type, found {found}"), span);
                TypeExpr::new(TypeKind::Error, span)
            }
        }
    }

    fn parse_type_path(&mut self) -> TypePath {
        let start = self.current_span().start;
        let mut segments = Vec::new();
        if let Some(first) = self.expect_ident("type name") {
            segments.push(first);
            while self.eat(&TokenKind::Dot).is_some() {
                if let Some(seg) = self.expect_ident("type path segment") {
                    segments.push(seg);
                } else {
                    break;
                }
            }
        }
        let args = if self.at(&TokenKind::LBracket) {
            self.parse_type_args()
        } else {
            Vec::new()
        };
        TypePath {
            segments,
            args,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_type_args(&mut self) -> Vec<TypeArg> {
        let mut args = Vec::new();
        if self.expect(&TokenKind::LBracket, "E0145").is_none() {
            return args;
        }
        while !self.at(&TokenKind::RBracket) && !self.at_eof() {
            args.push(self.parse_single_type_arg());
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect(&TokenKind::RBracket, "E0145");
        args
    }

    fn parse_single_type_arg(&mut self) -> TypeArg {
        if matches!(
            self.current_kind(),
            TokenKind::IntLit(_)
                | TokenKind::FloatLit(_)
                | TokenKind::CharLit(_)
                | TokenKind::StringLit(_)
                | TokenKind::KwTrue
                | TokenKind::KwFalse
                | TokenKind::Minus
                | TokenKind::At
        ) {
            return TypeArg::ConstExpr(self.parse_expr());
        }

        let saved_pos = self.pos;
        let saved_diags = self.diagnostics.len();
        let ty = self.parse_type_expr();
        if matches!(self.current_kind(), TokenKind::Comma | TokenKind::RBracket)
            && !matches!(ty.kind, TypeKind::Error)
        {
            TypeArg::Type(ty)
        } else {
            self.pos = saved_pos;
            self.diagnostics.truncate(saved_diags);
            TypeArg::ConstExpr(self.parse_expr())
        }
    }

    // -------------------------------------------------------------------------
    // Blocks & Statements
    // -------------------------------------------------------------------------

    fn parse_block(&mut self) -> Block {
        let start = self.current_span().start;
        if self.expect(&TokenKind::LBrace, "E0150").is_none() {
            return Block {
                stmts: Vec::new(),
                tail: None,
                span: Span::point(start),
            };
        }

        let mut stmts = Vec::new();
        let mut tail = None;

        while !self.at(&TokenKind::RBrace) && !self.at_eof() {
            let before = self.pos;
            match self.current_kind() {
                TokenKind::Semi => {
                    let tok = self.advance();
                    stmts.push(Stmt::new(StmtKind::Empty, tok.span));
                }
                TokenKind::KwLet => {
                    stmts.push(self.parse_let_stmt());
                }
                TokenKind::KwVar => {
                    stmts.push(self.parse_var_stmt());
                }
                TokenKind::KwDefer => {
                    stmts.push(self.parse_defer_stmt());
                }
                TokenKind::KwParallel => {
                    stmts.push(self.parse_parallel_stmt());
                }
                TokenKind::KwFn
                | TokenKind::KwStruct
                | TokenKind::KwFrozen
                | TokenKind::KwResilient
                | TokenKind::KwEnum
                | TokenKind::KwInterface
                | TokenKind::KwImpl
                | TokenKind::KwType
                | TokenKind::KwConst => {
                    if let Some(item) = self.parse_item() {
                        let span = item.span;
                        stmts.push(Stmt::new(StmtKind::Item(Box::new(item)), span));
                    } else {
                        self.synchronize_stmt();
                    }
                }
                _ => {
                    let expr = self.parse_expr();
                    if self.eat(&TokenKind::Semi).is_some() {
                        let span = Span::new(expr.span.start, self.prev_span().end);
                        stmts.push(Stmt::new(
                            StmtKind::Expr {
                                expr,
                                has_semi: true,
                            },
                            span,
                        ));
                    } else if self.at(&TokenKind::RBrace) {
                        tail = Some(Box::new(expr));
                        break;
                    } else if expr_ends_with_block(&expr) {
                        let span = expr.span;
                        stmts.push(Stmt::new(
                            StmtKind::Expr {
                                expr,
                                has_semi: false,
                            },
                            span,
                        ));
                    } else {
                        let span = self.current_span();
                        self.error("E0101", "expected `;` after statement", span);
                        let stmt_span = expr.span;
                        stmts.push(Stmt::new(
                            StmtKind::Expr {
                                expr,
                                has_semi: false,
                            },
                            stmt_span,
                        ));
                        self.synchronize_stmt();
                    }
                }
            }

            if self.pos == before && !self.at(&TokenKind::RBrace) && !self.at_eof() {
                self.advance();
            }
        }

        let _ = self.expect(&TokenKind::RBrace, "E0150");
        Block {
            stmts,
            tail,
            span: Span::new(start, self.prev_span().end),
        }
    }

    fn parse_let_stmt(&mut self) -> Stmt {
        let start = self.advance().span.start; // 'let'
        let pattern = self.parse_pattern();
        let ty = if self.eat(&TokenKind::Colon).is_some() {
            Some(self.parse_type_expr())
        } else {
            None
        };
        let _ = self.expect(&TokenKind::Eq, "E0151");
        let value = self.parse_expr();
        if self.expect(&TokenKind::Semi, "E0101").is_none() {
            self.synchronize_stmt();
        }
        Stmt::new(
            StmtKind::Let { pattern, ty, value },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_var_stmt(&mut self) -> Stmt {
        let start = self.advance().span.start; // 'var'
        let name = self
            .expect_ident("variable name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let ty = if self.eat(&TokenKind::Colon).is_some() {
            Some(self.parse_type_expr())
        } else {
            None
        };
        let _ = self.expect(&TokenKind::Eq, "E0152");
        let value = self.parse_expr();
        if self.expect(&TokenKind::Semi, "E0101").is_none() {
            self.synchronize_stmt();
        }
        Stmt::new(
            StmtKind::Var { name, ty, value },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_defer_stmt(&mut self) -> Stmt {
        let start = self.advance().span.start; // 'defer'
        let body = if self.at(&TokenKind::LBrace) {
            let block = self.parse_block();
            let span = block.span;
            Expr::new(ExprKind::Block(block), span)
        } else {
            let expr = self.parse_expr();
            if self.expect(&TokenKind::Semi, "E0101").is_none() {
                self.synchronize_stmt();
            }
            expr
        };
        Stmt::new(
            StmtKind::Defer { body },
            Span::new(start, self.prev_span().end),
        )
    }

    /// Parses a scoped `parallel { ... }` structured concurrency statement (ADR-12).
    fn parse_parallel_stmt(&mut self) -> Stmt {
        let parallel_expr = self.parse_parallel_expr();
        let has_semi = self.eat(&TokenKind::Semi).is_some();
        let span = Span::new(parallel_expr.span.start, self.prev_span().end);
        Stmt::new(
            StmtKind::Expr {
                expr: parallel_expr,
                has_semi,
            },
            span,
        )
    }

    /// Parses a scoped `parallel { ... }` structured concurrency expression (ADR-12).
    ///
    /// Supports both block-per-branch (`parallel { { a = 1; } { b = 2; } }`) and
    /// statement-per-branch (`parallel { a = 1; b = 2; }`), as well as mixed forms.
    fn parse_parallel_expr(&mut self) -> Expr {
        let kw_tok = self.advance(); // 'parallel'
        let kw_span = kw_tok.span;
        let body = self.parse_block();
        let end = body.span.end;

        let mut branch_args = Vec::new();
        for stmt in body.stmts {
            match stmt.kind {
                StmtKind::Empty => {}
                StmtKind::Expr {
                    expr:
                        Expr {
                            kind: ExprKind::Block(branch_block),
                            span: branch_span,
                        },
                    ..
                } => {
                    branch_args.push(CallArg {
                        mode: ArgMode::Default,
                        expr: Expr::new(ExprKind::Block(branch_block), branch_span),
                        span: branch_span,
                    });
                }
                _ => {
                    let branch_span = stmt.span;
                    let branch_block = Block {
                        stmts: vec![stmt],
                        tail: None,
                        span: branch_span,
                    };
                    branch_args.push(CallArg {
                        mode: ArgMode::Default,
                        expr: Expr::new(ExprKind::Block(branch_block), branch_span),
                        span: branch_span,
                    });
                }
            }
        }
        if let Some(tail) = body.tail {
            let tail = *tail;
            let branch_span = tail.span;
            let branch_expr = match tail.kind {
                ExprKind::Block(branch_block) => {
                    Expr::new(ExprKind::Block(branch_block), branch_span)
                }
                _ => {
                    let branch_block = Block {
                        stmts: vec![Stmt::new(
                            StmtKind::Expr {
                                expr: tail,
                                has_semi: false,
                            },
                            branch_span,
                        )],
                        tail: None,
                        span: branch_span,
                    };
                    Expr::new(ExprKind::Block(branch_block), branch_span)
                }
            };
            branch_args.push(CallArg {
                mode: ArgMode::Default,
                expr: branch_expr,
                span: branch_span,
            });
        }

        let span = Span::new(kw_span.start, end);
        Expr::new(
            ExprKind::BuiltinCall {
                name: Ident::new("parallel", kw_span),
                type_args: Vec::new(),
                args: branch_args,
            },
            span,
        )
    }

    // -------------------------------------------------------------------------
    // Expressions (Pratt parser)
    // -------------------------------------------------------------------------

    fn parse_expr(&mut self) -> Expr {
        self.parse_expr_bp(0)
    }

    fn at_expr_start(&self) -> bool {
        starts_expr(self.current_kind())
            || (self.at(&TokenKind::Dot) && self.peek_kind(1) == Some(&TokenKind::LBrace))
    }

    fn parse_expr_bp(&mut self, min_bp: u8) -> Expr {
        let mut lhs = self.parse_prefix_expr();

        loop {
            // Postfix operators (highest precedence)
            match self.current_kind() {
                TokenKind::Question => {
                    let q_span = self.advance().span;
                    let span = lhs.span.merge(q_span);
                    lhs = Expr::new(
                        ExprKind::Try {
                            expr: Box::new(lhs),
                        },
                        span,
                    );
                    continue;
                }
                TokenKind::LParen => {
                    let args = self.parse_call_args();
                    let span = Span::new(lhs.span.start, self.prev_span().end);
                    lhs = Expr::new(
                        ExprKind::Call {
                            callee: Box::new(lhs),
                            args,
                        },
                        span,
                    );
                    continue;
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = self.parse_expr();
                    let _ = self.expect(&TokenKind::RBracket, "E0160");
                    let span = Span::new(lhs.span.start, self.prev_span().end);
                    lhs = Expr::new(
                        ExprKind::Index {
                            receiver: Box::new(lhs),
                            index: Box::new(index),
                        },
                        span,
                    );
                    continue;
                }
                TokenKind::Dot => {
                    if self.peek_kind(1) == Some(&TokenKind::LBrace)
                        && let Some((segments, type_args)) = flatten_path_expr(&lhs)
                    {
                        self.advance(); // consume '.'
                        let fields = self.parse_struct_lit_fields();
                        let span = Span::new(lhs.span.start, self.prev_span().end);
                        lhs = Expr::new(
                            ExprKind::StructLit {
                                path: segments,
                                type_args,
                                fields,
                            },
                            span,
                        );
                        continue;
                    }
                    self.advance();
                    let field = match self.current_kind().clone() {
                        TokenKind::Ident(name) => {
                            let span = self.advance().span;
                            Ident::new(name, span)
                        }
                        TokenKind::IntLit(num) => {
                            let span = self.advance().span;
                            Ident::new(num, span)
                        }
                        _ => {
                            let found = self.current_kind().describe();
                            let span = self.current_span();
                            self.error(
                                "E0161",
                                format!("expected field or method name after `.`, found {found}"),
                                span,
                            );
                            break;
                        }
                    };

                    let type_args = if self.at(&TokenKind::Dot)
                        && self.peek_kind(1) == Some(&TokenKind::LBracket)
                    {
                        self.advance();
                        self.parse_type_args()
                    } else {
                        Vec::new()
                    };

                    if self.at(&TokenKind::LParen) {
                        let args = self.parse_call_args();
                        let span = Span::new(lhs.span.start, self.prev_span().end);
                        lhs = Expr::new(
                            ExprKind::MethodCall {
                                receiver: Box::new(lhs),
                                method: field,
                                type_args,
                                args,
                            },
                            span,
                        );
                    } else if !type_args.is_empty()
                        && self.at(&TokenKind::Dot)
                        && self.peek_kind(1) == Some(&TokenKind::LBrace)
                        && let Some((mut segments, prev_targs)) = flatten_path_expr(&lhs)
                        && prev_targs.is_empty()
                    {
                        segments.push(field);
                        self.advance(); // consume '.'
                        let fields = self.parse_struct_lit_fields();
                        let span = Span::new(lhs.span.start, self.prev_span().end);
                        lhs = Expr::new(
                            ExprKind::StructLit {
                                path: segments,
                                type_args,
                                fields,
                            },
                            span,
                        );
                    } else {
                        let span = lhs.span.merge(field.span);
                        lhs = Expr::new(
                            ExprKind::Field {
                                receiver: Box::new(lhs),
                                field,
                            },
                            span,
                        );
                    }
                    continue;
                }
                _ => {}
            }

            // `as Type` cast (precedence 26, above multiplicative, below prefix unary)
            if self.at(&TokenKind::KwAs) {
                let l_bp = 26;
                if l_bp < min_bp {
                    break;
                }
                self.advance();
                let ty = self.parse_type_expr();
                let span = lhs.span.merge(ty.span);
                lhs = Expr::new(
                    ExprKind::Cast {
                        expr: Box::new(lhs),
                        ty,
                    },
                    span,
                );
                continue;
            }

            // `catch [err =>] expr` (precedence 6, right-associative, below `||` / comparisons / `as`)
            if self.at(&TokenKind::KwCatch) {
                let (l_bp, r_bp) = (6, 6);
                if l_bp < min_bp {
                    break;
                }
                self.advance();
                let err_binding = if matches!(self.current_kind(), TokenKind::Ident(_))
                    && self.peek_kind(1) == Some(&TokenKind::FatArrow)
                {
                    let ident = self.expect_ident("error binding name");
                    let _ = self.expect(&TokenKind::FatArrow, "E0162");
                    ident
                } else {
                    None
                };
                let handler = if err_binding.is_some() {
                    self.parse_expr_bp(0)
                } else {
                    self.parse_expr_bp(r_bp)
                };
                let span = lhs.span.merge(handler.span);
                lhs = Expr::new(
                    ExprKind::Catch {
                        expr: Box::new(lhs),
                        err_binding,
                        handler: Box::new(handler),
                    },
                    span,
                );
                continue;
            }

            // Assignment operators (precedence 2, right-associative)
            if let Some(assign_op) = token_to_assign_op(self.current_kind()) {
                let (l_bp, r_bp) = (2, 2);
                if l_bp < min_bp {
                    break;
                }
                self.advance();
                let value = self.parse_expr_bp(r_bp);
                let span = lhs.span.merge(value.span);
                lhs = Expr::new(
                    ExprKind::Assign {
                        op: assign_op,
                        target: Box::new(lhs),
                        value: Box::new(value),
                    },
                    span,
                );
                continue;
            }

            // Range operators `..` / `..=` (precedence 4)
            if matches!(self.current_kind(), TokenKind::DotDot | TokenKind::DotDotEq) {
                let l_bp = 4;
                if l_bp < min_bp {
                    break;
                }
                let lhs_start = lhs.span.start;
                let inclusive = self.at(&TokenKind::DotDotEq);
                let op_span = self.advance().span;
                let end = if self.at_expr_start() {
                    Some(Box::new(self.parse_expr_bp(l_bp + 1)))
                } else {
                    None
                };
                let end_pos = end.as_ref().map_or(op_span.end, |e| e.span.end);
                lhs = Expr::new(
                    ExprKind::Range {
                        start: Some(Box::new(lhs)),
                        end,
                        inclusive,
                    },
                    Span::new(lhs_start, end_pos),
                );
                continue;
            }

            // Binary operators
            if let Some((op, l_bp, r_bp)) = token_to_binary_op(self.current_kind()) {
                if l_bp < min_bp {
                    break;
                }
                self.advance();
                let rhs = self.parse_expr_bp(r_bp);
                let span = lhs.span.merge(rhs.span);
                lhs = Expr::new(
                    ExprKind::Binary {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    span,
                );
                continue;
            }

            break;
        }

        lhs
    }

    fn parse_prefix_expr(&mut self) -> Expr {
        let start = self.current_span().start;
        match self.current_kind().clone() {
            TokenKind::Minus => {
                self.advance();
                let expr = self.parse_expr_bp(28);
                let span = Span::new(start, expr.span.end);
                Expr::new(
                    ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    span,
                )
            }
            TokenKind::Bang => {
                self.advance();
                let expr = self.parse_expr_bp(28);
                let span = Span::new(start, expr.span.end);
                Expr::new(
                    ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    },
                    span,
                )
            }
            TokenKind::Tilde => {
                self.advance();
                let expr = self.parse_expr_bp(28);
                let span = Span::new(start, expr.span.end);
                Expr::new(
                    ExprKind::Unary {
                        op: UnaryOp::BitNot,
                        expr: Box::new(expr),
                    },
                    span,
                )
            }
            TokenKind::Star => {
                self.advance();
                let expr = self.parse_expr_bp(28);
                let span = Span::new(start, expr.span.end);
                Expr::new(
                    ExprKind::Unary {
                        op: UnaryOp::Deref,
                        expr: Box::new(expr),
                    },
                    span,
                )
            }
            TokenKind::IntLit(v) => {
                let span = self.advance().span;
                Expr::new(ExprKind::Literal(Literal::Int(v)), span)
            }
            TokenKind::FloatLit(v) => {
                let span = self.advance().span;
                Expr::new(ExprKind::Literal(Literal::Float(v)), span)
            }
            TokenKind::CharLit(c) => {
                let span = self.advance().span;
                Expr::new(ExprKind::Literal(Literal::Char(c)), span)
            }
            TokenKind::StringLit(s) => {
                let span = self.advance().span;
                Expr::new(ExprKind::Literal(Literal::String(s)), span)
            }
            TokenKind::KwTrue => {
                let span = self.advance().span;
                Expr::new(ExprKind::Literal(Literal::Bool(true)), span)
            }
            TokenKind::KwFalse => {
                let span = self.advance().span;
                Expr::new(ExprKind::Literal(Literal::Bool(false)), span)
            }
            TokenKind::At => self.parse_builtin_call(),
            TokenKind::Dot if self.peek_kind(1) == Some(&TokenKind::LBrace) => {
                self.advance(); // consume '.'
                let fields = self.parse_struct_lit_fields();
                Expr::new(
                    ExprKind::StructLit {
                        path: Vec::new(),
                        type_args: Vec::new(),
                        fields,
                    },
                    Span::new(start, self.prev_span().end),
                )
            }
            TokenKind::Ident(_) => self.parse_path_or_struct_lit(),
            TokenKind::LParen => self.parse_paren_or_tuple(),
            TokenKind::LBracket => self.parse_array_lit(),
            TokenKind::LBrace => {
                let block = self.parse_block();
                let span = block.span;
                Expr::new(ExprKind::Block(block), span)
            }
            TokenKind::KwIf => self.parse_if_expr(false),
            TokenKind::KwWhile => self.parse_while_expr(),
            TokenKind::KwFor => self.parse_for_expr(false),
            TokenKind::KwLoop => {
                self.advance();
                let mut max_iters = None;
                if self.eat(&TokenKind::LParen).is_some() {
                    if let Some(id) = self.expect_ident("loop bound key `max`") {
                        if id.name != "max" {
                            self.error(
                                "E0105",
                                format!(
                                    "expected `max` in bounded `loop(max = N)`, found `{}`",
                                    id.name
                                ),
                                id.span,
                            );
                        }
                        let _ = self.expect(&TokenKind::Eq, "E0105");
                        max_iters = Some(Box::new(self.parse_expr()));
                    }
                    let _ = self.expect(&TokenKind::RParen, "E0107");
                }
                let body = self.parse_block();
                let span = Span::new(start, body.span.end);
                Expr::new(ExprKind::Loop { max_iters, body }, span)
            }
            TokenKind::KwMatch => self.parse_match_expr(),
            TokenKind::KwWith => self.parse_with_expr(),
            TokenKind::KwComptime => {
                self.advance();
                match self.current_kind() {
                    TokenKind::KwIf => self.parse_if_expr(true),
                    TokenKind::KwFor => self.parse_for_expr(true),
                    TokenKind::LBrace => {
                        let body = self.parse_block();
                        let span = Span::new(start, body.span.end);
                        Expr::new(ExprKind::Comptime { body }, span)
                    }
                    _ => {
                        let span = self.current_span();
                        self.error(
                            "E0163",
                            "expected `if`, `for`, or `{` after `comptime`",
                            span,
                        );
                        Expr::new(ExprKind::Error, Span::new(start, span.end))
                    }
                }
            }
            TokenKind::KwRaw => {
                self.advance();
                let mut caps = Vec::new();
                if self.eat(&TokenKind::LParen).is_some() {
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        if let Some(ident) = self.expect_ident("raw capability name") {
                            caps.push(ident);
                        } else {
                            break;
                        }
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RParen, "E0164");
                }
                let body = self.parse_block();
                let span = Span::new(start, body.span.end);
                Expr::new(ExprKind::Raw { caps, body }, span)
            }
            TokenKind::KwParallel => self.parse_parallel_expr(),
            TokenKind::KwReturn => {
                self.advance();
                let value = if self.at_expr_start() {
                    Some(Box::new(self.parse_expr_bp(0)))
                } else {
                    None
                };
                let end = value.as_ref().map_or(self.prev_span().end, |v| v.span.end);
                Expr::new(ExprKind::Return { value }, Span::new(start, end))
            }
            TokenKind::KwYield => {
                self.advance();
                let is_inout = self.eat(&TokenKind::KwInout).is_some();
                let value = self.parse_expr_bp(0);
                let end = value.span.end;
                Expr::new(
                    ExprKind::Yield {
                        is_inout,
                        value: Box::new(value),
                    },
                    Span::new(start, end),
                )
            }
            TokenKind::KwFail => {
                self.advance();
                let error = self.parse_expr_bp(0);
                let end = error.span.end;
                Expr::new(
                    ExprKind::Fail {
                        error: Box::new(error),
                    },
                    Span::new(start, end),
                )
            }
            TokenKind::KwBreak => {
                self.advance();
                let value = if self.at_expr_start() {
                    Some(Box::new(self.parse_expr_bp(0)))
                } else {
                    None
                };
                let end = value.as_ref().map_or(self.prev_span().end, |v| v.span.end);
                Expr::new(ExprKind::Break { value }, Span::new(start, end))
            }
            TokenKind::DotDot | TokenKind::DotDotEq => {
                let inclusive = self.at(&TokenKind::DotDotEq);
                let op_span = self.advance().span;
                let end = if self.at_expr_start() {
                    Some(Box::new(self.parse_expr_bp(5)))
                } else {
                    None
                };
                let end_pos = end.as_ref().map_or(op_span.end, |e| e.span.end);
                Expr::new(
                    ExprKind::Range {
                        start: None,
                        end,
                        inclusive,
                    },
                    Span::new(start, end_pos),
                )
            }
            TokenKind::KwContinue => {
                let span = self.advance().span;
                Expr::new(ExprKind::Continue, span)
            }
            _ => {
                let found = self.current_kind().describe();
                let span = self.current_span();
                self.error("E0164", format!("expected expression, found {found}"), span);
                Expr::new(ExprKind::Error, span)
            }
        }
    }

    fn parse_builtin_call(&mut self) -> Expr {
        let start = self.advance().span.start; // '@'
        let name = self
            .expect_ident("built-in intrinsic name")
            .unwrap_or_else(|| Ident::new("<error>", self.current_span()));
        let type_args =
            if self.at(&TokenKind::Dot) && self.peek_kind(1) == Some(&TokenKind::LBracket) {
                self.advance();
                self.parse_type_args()
            } else {
                Vec::new()
            };
        let args = if self.at(&TokenKind::LParen) {
            self.parse_call_args()
        } else {
            Vec::new()
        };
        Expr::new(
            ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_struct_lit_fields(&mut self) -> Vec<FieldInit> {
        let mut fields = Vec::new();
        if self.expect(&TokenKind::LBrace, "E0165").is_none() {
            return fields;
        }
        while !self.at(&TokenKind::RBrace) && !self.at_eof() {
            let f_start = self.current_span().start;
            let Some(name) = self.expect_ident("field name") else {
                break;
            };
            let value = if self.eat(&TokenKind::Colon).is_some() {
                Some(self.parse_expr())
            } else {
                None
            };
            fields.push(FieldInit {
                name,
                value,
                span: Span::new(f_start, self.prev_span().end),
            });
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect(&TokenKind::RBrace, "E0165");
        fields
    }

    fn parse_path_or_struct_lit(&mut self) -> Expr {
        let start = self.current_span().start;
        let mut segments = Vec::new();
        let mut type_args = Vec::new();

        if let Some(first) = self.expect_ident("identifier") {
            segments.push(first);
            if self.at(&TokenKind::Dot) && self.peek_kind(1) == Some(&TokenKind::LBracket) {
                self.advance();
                type_args = self.parse_type_args();
            }
        }

        if self.at(&TokenKind::Dot) && self.peek_kind(1) == Some(&TokenKind::LBrace) {
            self.advance(); // consume '.'
            let fields = self.parse_struct_lit_fields();
            return Expr::new(
                ExprKind::StructLit {
                    path: segments,
                    type_args,
                    fields,
                },
                Span::new(start, self.prev_span().end),
            );
        }

        Expr::new(
            ExprKind::Path {
                segments,
                type_args,
            },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_call_args(&mut self) -> Vec<CallArg> {
        let mut args = Vec::new();
        if self.expect(&TokenKind::LParen, "E0166").is_none() {
            return args;
        }
        while !self.at(&TokenKind::RParen) && !self.at_eof() {
            let a_start = self.current_span().start;
            let mode = if self.eat(&TokenKind::KwInout).is_some() {
                ArgMode::Inout
            } else if self.eat(&TokenKind::KwSink).is_some() {
                ArgMode::Sink
            } else {
                ArgMode::Default
            };
            let expr = self.parse_expr();
            args.push(CallArg {
                mode,
                span: Span::new(a_start, expr.span.end),
                expr,
            });
            if self.eat(&TokenKind::Comma).is_none() {
                break;
            }
        }
        let _ = self.expect(&TokenKind::RParen, "E0166");
        args
    }

    fn parse_paren_or_tuple(&mut self) -> Expr {
        let start = self.advance().span.start; // '('
        if self.eat(&TokenKind::RParen).is_some() {
            return Expr::new(
                ExprKind::TupleLit(Vec::new()),
                Span::new(start, self.prev_span().end),
            );
        }
        let first = self.parse_expr();
        if self.eat(&TokenKind::Comma).is_some() {
            let mut elems = vec![first];
            while !self.at(&TokenKind::RParen) && !self.at_eof() {
                elems.push(self.parse_expr());
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
            }
            let _ = self.expect(&TokenKind::RParen, "E0167");
            Expr::new(
                ExprKind::TupleLit(elems),
                Span::new(start, self.prev_span().end),
            )
        } else {
            let _ = self.expect(&TokenKind::RParen, "E0167");
            Expr::new(first.kind, Span::new(start, self.prev_span().end))
        }
    }

    fn parse_array_lit(&mut self) -> Expr {
        let start = self.advance().span.start; // '['
        if self.eat(&TokenKind::RBracket).is_some() {
            return Expr::new(
                ExprKind::ArrayLit(Vec::new()),
                Span::new(start, self.prev_span().end),
            );
        }
        let first = self.parse_expr();
        if self.eat(&TokenKind::Semi).is_some() {
            let count = self.parse_expr();
            let _ = self.expect(&TokenKind::RBracket, "E0168");
            return Expr::new(
                ExprKind::ArrayRepeat {
                    value: Box::new(first),
                    count: Box::new(count),
                },
                Span::new(start, self.prev_span().end),
            );
        }
        let mut elems = vec![first];
        while self.eat(&TokenKind::Comma).is_some() {
            if self.at(&TokenKind::RBracket) {
                break;
            }
            elems.push(self.parse_expr());
        }
        let _ = self.expect(&TokenKind::RBracket, "E0168");
        Expr::new(
            ExprKind::ArrayLit(elems),
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_if_expr(&mut self, is_comptime: bool) -> Expr {
        let start = self.advance().span.start; // 'if'
        let cond = self.parse_expr();
        let then_branch = self.parse_block();
        let else_branch = if self.eat(&TokenKind::KwElse).is_some() {
            if self.at(&TokenKind::KwIf) {
                Some(Box::new(self.parse_if_expr(is_comptime)))
            } else {
                let block = self.parse_block();
                let span = block.span;
                Some(Box::new(Expr::new(ExprKind::Block(block), span)))
            }
        } else {
            None
        };
        Expr::new(
            ExprKind::If {
                is_comptime,
                cond: Box::new(cond),
                then_branch,
                else_branch,
            },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_while_expr(&mut self) -> Expr {
        let start = self.advance().span.start; // 'while'
        let cond = self.parse_expr();
        let body = self.parse_block();
        Expr::new(
            ExprKind::While {
                cond: Box::new(cond),
                body,
            },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_for_expr(&mut self, is_comptime: bool) -> Expr {
        let start = self.advance().span.start; // 'for'
        let binding = self.parse_pattern();
        let _ = self.expect(&TokenKind::KwIn, "E0169");
        let iter = self.parse_expr();
        let body = self.parse_block();
        Expr::new(
            ExprKind::For {
                is_comptime,
                binding,
                iter: Box::new(iter),
                body,
            },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_match_expr(&mut self) -> Expr {
        let start = self.advance().span.start; // 'match'
        let scrutinee = self.parse_expr();
        let mut arms = Vec::new();
        if self.expect(&TokenKind::LBrace, "E0170").is_some() {
            while !self.at(&TokenKind::RBrace) && !self.at_eof() {
                let arm_start = self.current_span().start;
                let pattern = self.parse_pattern();
                let guard = if self.eat(&TokenKind::KwIf).is_some() {
                    Some(self.parse_expr())
                } else {
                    None
                };
                let _ = self.expect(&TokenKind::FatArrow, "E0171");
                let body = self.parse_expr();
                arms.push(MatchArm {
                    pattern,
                    guard,
                    body,
                    span: Span::new(arm_start, self.prev_span().end),
                });
                let _ = self.eat(&TokenKind::Comma);
            }
            let _ = self.expect(&TokenKind::RBrace, "E0170");
        }
        Expr::new(
            ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_with_expr(&mut self) -> Expr {
        let start = self.advance().span.start; // 'with'
        let mut bindings = Vec::new();
        if self.expect(&TokenKind::LParen, "E0172").is_some() {
            while !self.at(&TokenKind::RParen) && !self.at_eof() {
                let b_start = self.current_span().start;
                let is_inout = self.eat(&TokenKind::KwInout).is_some();
                let Some(name) = self.expect_ident("capability binding name") else {
                    break;
                };
                let _ = self.expect(&TokenKind::Eq, "E0173");
                let value = self.parse_expr();
                bindings.push(WithBinding {
                    is_inout,
                    name,
                    span: Span::new(b_start, value.span.end),
                    value,
                });
                if self.eat(&TokenKind::Comma).is_none() {
                    break;
                }
            }
            let _ = self.expect(&TokenKind::RParen, "E0172");
        }
        let body = self.parse_block();
        Expr::new(
            ExprKind::With { bindings, body },
            Span::new(start, self.prev_span().end),
        )
    }

    // -------------------------------------------------------------------------
    // Patterns
    // -------------------------------------------------------------------------

    fn parse_pattern(&mut self) -> Pattern {
        let first = self.parse_single_pattern();
        if !self.at(&TokenKind::Pipe) {
            return first;
        }
        let start = first.span.start;
        let mut alts = vec![first];
        while self.eat(&TokenKind::Pipe).is_some() {
            alts.push(self.parse_single_pattern());
        }
        Pattern::new(
            PatternKind::Or(alts),
            Span::new(start, self.prev_span().end),
        )
    }

    fn parse_single_pattern(&mut self) -> Pattern {
        let start = self.current_span().start;
        match self.current_kind().clone() {
            TokenKind::Ident(ref name) if name == "_" => {
                let span = self.advance().span;
                Pattern::new(PatternKind::Wildcard, span)
            }
            TokenKind::Ident(name) => {
                let first_span = self.advance().span;
                let mut path = vec![Ident::new(name, first_span)];
                while self.eat(&TokenKind::Dot).is_some() {
                    if let Some(seg) = self.expect_ident("pattern path segment") {
                        path.push(seg);
                    } else {
                        break;
                    }
                }
                if self.eat(&TokenKind::LParen).is_some() {
                    let mut args = Vec::new();
                    while !self.at(&TokenKind::RParen) && !self.at_eof() {
                        args.push(self.parse_pattern());
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let _ = self.expect(&TokenKind::RParen, "E0180");
                    Pattern::new(
                        PatternKind::Variant { path, args },
                        Span::new(start, self.prev_span().end),
                    )
                } else if self.eat(&TokenKind::LBrace).is_some() {
                    let mut fields = Vec::new();
                    let mut has_rest = false;
                    while !self.at(&TokenKind::RBrace) && !self.at_eof() {
                        if self.eat(&TokenKind::DotDot).is_some() {
                            has_rest = true;
                            let _ = self.eat(&TokenKind::Comma);
                            break;
                        }
                        let f_start = self.current_span().start;
                        let Some(f_name) = self.expect_ident("pattern field name") else {
                            break;
                        };
                        let pattern = if self.eat(&TokenKind::Colon).is_some() {
                            Some(self.parse_pattern())
                        } else {
                            None
                        };
                        fields.push(PatField {
                            name: f_name,
                            pattern,
                            span: Span::new(f_start, self.prev_span().end),
                        });
                        if self.eat(&TokenKind::Comma).is_none() {
                            break;
                        }
                    }
                    let _ = self.expect(&TokenKind::RBrace, "E0181");
                    Pattern::new(
                        PatternKind::Struct {
                            path,
                            fields,
                            has_rest,
                        },
                        Span::new(start, self.prev_span().end),
                    )
                } else if path.len() == 1 {
                    let ident = path.pop().expect("len == 1");
                    let span = ident.span;
                    Pattern::new(PatternKind::Ident(ident), span)
                } else {
                    Pattern::new(
                        PatternKind::Variant {
                            path,
                            args: Vec::new(),
                        },
                        Span::new(start, self.prev_span().end),
                    )
                }
            }
            TokenKind::LParen => {
                self.advance();
                let mut elems = Vec::new();
                while !self.at(&TokenKind::RParen) && !self.at_eof() {
                    elems.push(self.parse_pattern());
                    if self.eat(&TokenKind::Comma).is_none() {
                        break;
                    }
                }
                let _ = self.expect(&TokenKind::RParen, "E0182");
                Pattern::new(
                    PatternKind::Tuple(elems),
                    Span::new(start, self.prev_span().end),
                )
            }
            TokenKind::IntLit(_)
            | TokenKind::FloatLit(_)
            | TokenKind::CharLit(_)
            | TokenKind::StringLit(_)
            | TokenKind::KwTrue
            | TokenKind::KwFalse => {
                let lit = self.consume_literal();
                if matches!(self.current_kind(), TokenKind::DotDot | TokenKind::DotDotEq) {
                    let inclusive = self.at(&TokenKind::DotDotEq);
                    self.advance();
                    let end_lit = self.consume_literal();
                    Pattern::new(
                        PatternKind::Range {
                            start: lit,
                            end: end_lit,
                            inclusive,
                        },
                        Span::new(start, self.prev_span().end),
                    )
                } else {
                    Pattern::new(
                        PatternKind::Literal(lit),
                        Span::new(start, self.prev_span().end),
                    )
                }
            }
            _ => {
                let found = self.current_kind().describe();
                let span = self.current_span();
                self.error("E0183", format!("expected pattern, found {found}"), span);
                Pattern::new(PatternKind::Error, span)
            }
        }
    }

    fn consume_literal(&mut self) -> Literal {
        match self.advance().kind {
            TokenKind::IntLit(v) => Literal::Int(v),
            TokenKind::FloatLit(v) => Literal::Float(v),
            TokenKind::CharLit(c) => Literal::Char(c),
            TokenKind::StringLit(s) => Literal::String(s),
            TokenKind::KwTrue => Literal::Bool(true),
            TokenKind::KwFalse => Literal::Bool(false),
            _ => Literal::Bool(false),
        }
    }
}

fn token_to_assign_op(kind: &TokenKind) -> Option<AssignOp> {
    Some(match kind {
        TokenKind::Eq => AssignOp::Assign,
        TokenKind::PlusEq => AssignOp::AddAssign,
        TokenKind::MinusEq => AssignOp::SubAssign,
        TokenKind::StarEq => AssignOp::MulAssign,
        TokenKind::SlashEq => AssignOp::DivAssign,
        TokenKind::PercentEq => AssignOp::RemAssign,
        TokenKind::AmpEq => AssignOp::BitAndAssign,
        TokenKind::PipeEq => AssignOp::BitOrAssign,
        TokenKind::CaretEq => AssignOp::BitXorAssign,
        TokenKind::ShlEq => AssignOp::ShlAssign,
        TokenKind::ShrEq => AssignOp::ShrAssign,
        _ => return None,
    })
}

fn token_to_binary_op(kind: &TokenKind) -> Option<(BinaryOp, u8, u8)> {
    Some(match kind {
        TokenKind::PipePipe => (BinaryOp::Or, 8, 9),
        TokenKind::AmpAmp => (BinaryOp::And, 10, 11),
        TokenKind::EqEq => (BinaryOp::Eq, 12, 13),
        TokenKind::BangEq => (BinaryOp::Ne, 12, 13),
        TokenKind::Lt => (BinaryOp::Lt, 12, 13),
        TokenKind::LtEq => (BinaryOp::Le, 12, 13),
        TokenKind::Gt => (BinaryOp::Gt, 12, 13),
        TokenKind::GtEq => (BinaryOp::Ge, 12, 13),
        TokenKind::Pipe => (BinaryOp::BitOr, 14, 15),
        TokenKind::Caret => (BinaryOp::BitXor, 16, 17),
        TokenKind::Amp => (BinaryOp::BitAnd, 18, 19),
        TokenKind::Shl => (BinaryOp::Shl, 20, 21),
        TokenKind::Shr => (BinaryOp::Shr, 20, 21),
        TokenKind::Plus => (BinaryOp::Add, 22, 23),
        TokenKind::Minus => (BinaryOp::Sub, 22, 23),
        TokenKind::Star => (BinaryOp::Mul, 24, 25),
        TokenKind::Slash => (BinaryOp::Div, 24, 25),
        TokenKind::Percent => (BinaryOp::Rem, 24, 25),
        _ => return None,
    })
}

fn flatten_path_expr(expr: &Expr) -> Option<(Vec<Ident>, Vec<TypeArg>)> {
    match &expr.kind {
        ExprKind::Path {
            segments,
            type_args,
        } => Some((segments.clone(), type_args.clone())),
        ExprKind::Field { receiver, field } => {
            let (mut segs, targs) = flatten_path_expr(receiver)?;
            if !targs.is_empty() {
                return None;
            }
            segs.push(field.clone());
            Some((segs, Vec::new()))
        }
        _ => None,
    }
}

fn starts_expr(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident(_)
            | TokenKind::IntLit(_)
            | TokenKind::FloatLit(_)
            | TokenKind::CharLit(_)
            | TokenKind::StringLit(_)
            | TokenKind::KwTrue
            | TokenKind::KwFalse
            | TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::LBrace
            | TokenKind::Minus
            | TokenKind::Bang
            | TokenKind::Tilde
            | TokenKind::Star
            | TokenKind::At
            | TokenKind::KwIf
            | TokenKind::KwWhile
            | TokenKind::KwFor
            | TokenKind::KwLoop
            | TokenKind::KwMatch
            | TokenKind::KwWith
            | TokenKind::KwComptime
            | TokenKind::KwRaw
            | TokenKind::KwParallel
            | TokenKind::KwReturn
            | TokenKind::KwYield
            | TokenKind::KwFail
            | TokenKind::KwBreak
            | TokenKind::KwContinue
    )
}

fn expr_ends_with_block(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Block(_)
        | ExprKind::If { .. }
        | ExprKind::While { .. }
        | ExprKind::For { .. }
        | ExprKind::Loop { .. }
        | ExprKind::Match { .. }
        | ExprKind::With { .. }
        | ExprKind::Comptime { .. }
        | ExprKind::Raw { .. } => true,
        ExprKind::BuiltinCall { name, .. } => name.name == "parallel",
        _ => false,
    }
}
