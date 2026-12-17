//! Zero-dependency LSP server core with JSON-RPC framing (`Content-Length: N\r\n\r\n`)
//! and pure-Rust minimal JSON parser/serializer over `BufRead`/`Write` streams.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{self, BufRead, Write};

use fermix_syntax::ast::ItemKind;
use fermix_syntax::{Severity, SourceFile, Span, parse_named};

use crate::fmt::format_fermix_source;

// ============================================================================
// Pure-Rust minimal JSON value, parser, and serializer
// ============================================================================

/// Minimal zero-dependency JSON value (RFC 8259).
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    /// Creates an empty JSON object.
    pub fn object(entries: impl IntoIterator<Item = (impl Into<String>, JsonValue)>) -> Self {
        let mut map = BTreeMap::new();
        for (k, v) in entries {
            map.insert(k.into(), v);
        }
        Self::Object(map)
    }

    /// Parses a JSON document string into a [`JsonValue`].
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut parser = JsonParser::new(input);
        let value = parser.parse_value()?;
        parser.skip_ws();
        if parser.pos < parser.bytes.len() {
            return Err(format!("trailing characters at byte {}", parser.pos));
        }
        Ok(value)
    }

    /// Serializes this value into compact, deterministic JSON.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Int(n) => {
                let _ = write!(out, "{n}");
            }
            Self::Float(f) => {
                if f.is_finite() {
                    let _ = write!(out, "{f}");
                } else {
                    out.push_str("null");
                }
            }
            Self::String(s) => write_escaped_json_string(out, s),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_escaped_json_string(out, k);
                    out.push(':');
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

fn write_escaped_json_string(out: &mut String, s: &str) {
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

struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err("unexpected end of JSON input".to_owned());
        };
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal("true", JsonValue::Bool(true)),
            b'f' => self.expect_literal("false", JsonValue::Bool(false)),
            b'n' => self.expect_literal("null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!(
                "unexpected byte 0x{other:02x} at position {}",
                self.pos
            )),
        }
    }

    fn expect_literal(&mut self, lit: &str, val: JsonValue) -> Result<JsonValue, String> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("expected `{lit}` at byte {}", self.pos))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }

        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected string key at byte {}", self.pos));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!(
                    "expected `:` after object key at byte {}",
                    self.pos
                ));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("expected `,` or `}}` at byte {}", self.pos)),
            }
        }
        Ok(JsonValue::Object(map))
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }

        loop {
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(format!("expected `,` or `]` at byte {}", self.pos)),
            }
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(esc) = self.peek() else {
                    return Err("unterminated escape sequence in JSON string".to_owned());
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0C'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        let ch = if (0xD800..=0xDBFF).contains(&code) {
                            // Surrogate pair
                            if self.src[self.pos..].starts_with("\\u") {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    char::from_u32(combined).unwrap_or('\u{FFFD}')
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                '\u{FFFD}'
                            }
                        } else {
                            char::from_u32(code as u32).unwrap_or('\u{FFFD}')
                        };
                        out.push(ch);
                    }
                    other => {
                        return Err(format!("invalid JSON escape `\\{}`", other as char));
                    }
                }
            } else {
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| "invalid UTF-8 in JSON string".to_owned())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("incomplete \\uXXXX escape".to_owned());
        }
        let hex = &self.src[self.pos..self.pos + 4];
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid hex escape `{hex}`"))
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        let slice = &self.src[start..self.pos];
        if is_float {
            let f = slice
                .parse::<f64>()
                .map_err(|_| format!("invalid float `{slice}`"))?;
            Ok(JsonValue::Float(f))
        } else {
            let n = slice
                .parse::<i64>()
                .map_err(|_| format!("invalid integer `{slice}`"))?;
            Ok(JsonValue::Int(n))
        }
    }
}

// ============================================================================
// LSP JSON-RPC Framing (`Content-Length: N\r\n\r\n`)
// ============================================================================

/// Reads a single LSP JSON-RPC message framed with `Content-Length: N\r\n\r\n`.
///
/// Returns `Ok(None)` cleanly on EOF before any header line.
pub fn read_lsp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut content_length: Option<usize> = None;
    let mut saw_any_header = false;

    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading LSP headers",
            ));
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if saw_any_header {
                break;
            }
            continue;
        }
        saw_any_header = true;

        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("Content-Length")
        {
            let len = value.trim().parse::<usize>().map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid Content-Length header: {err}"),
                )
            })?;
            content_length = Some(len);
        }
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    String::from_utf8(body).map(Some).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("LSP body is not valid UTF-8: {err}"),
        )
    })
}

/// Writes a single LSP JSON-RPC message with `Content-Length: N\r\n\r\n` framing.
pub fn write_lsp_message<W: Write>(writer: &mut W, body: &str) -> io::Result<()> {
    write!(writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    writer.flush()
}

// ============================================================================
// LSP Server Core
// ============================================================================

/// Zero-dependency Language Server Protocol core for Fermix.
#[derive(Debug, Default)]
pub struct LspServer {
    documents: HashMap<String, String>,
    initialized: bool,
    shutdown_requested: bool,
    exit_requested: bool,
}

impl LspServer {
    /// Creates a new LSP server instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if `initialized` notification has been received.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Returns `true` if `shutdown` has been requested.
    pub fn is_shutdown(&self) -> bool {
        self.shutdown_requested
    }

    /// Runs the LSP server loop over `reader` and `writer` until `exit` or EOF.
    pub fn run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> io::Result<()> {
        while !self.exit_requested {
            let Some(raw) = read_lsp_message(reader)? else {
                break;
            };
            let outgoing = self.handle_message(&raw);
            for msg in outgoing {
                write_lsp_message(writer, &msg.to_json_string())?;
            }
        }
        Ok(())
    }

    /// Handles a single raw JSON-RPC message string and returns any outgoing responses/notifications.
    pub fn handle_message(&mut self, raw_json: &str) -> Vec<JsonValue> {
        let parsed = match JsonValue::parse(raw_json) {
            Ok(v) => v,
            Err(err) => {
                return vec![json_rpc_error(
                    JsonValue::Null,
                    -32700,
                    &format!("Parse error: {err}"),
                )];
            }
        };

        let id = parsed.get("id").cloned();
        let Some(method) = parsed.get("method").and_then(JsonValue::as_str) else {
            return Vec::new();
        };
        let params = parsed.get("params");

        match method {
            "initialize" => {
                let result = JsonValue::object([
                    (
                        "capabilities",
                        JsonValue::object([
                            ("textDocumentSync", JsonValue::Int(1)),
                            ("documentFormattingProvider", JsonValue::Bool(true)),
                            ("documentSymbolProvider", JsonValue::Bool(true)),
                        ]),
                    ),
                    (
                        "serverInfo",
                        JsonValue::object([
                            ("name", JsonValue::String("fermix-lsp".to_owned())),
                            ("version", JsonValue::String("0.2.0".to_owned())),
                        ]),
                    ),
                ]);
                vec![json_rpc_response(id.unwrap_or(JsonValue::Null), result)]
            }
            "initialized" => {
                self.initialized = true;
                Vec::new()
            }
            "textDocument/didOpen" => {
                if let Some((uri, text)) = extract_did_open(params) {
                    self.documents.insert(uri.clone(), text.clone());
                    vec![build_publish_diagnostics(&uri, &text)]
                } else {
                    Vec::new()
                }
            }
            "textDocument/didChange" => {
                if let Some((uri, text)) = extract_did_change(params) {
                    self.documents.insert(uri.clone(), text.clone());
                    vec![build_publish_diagnostics(&uri, &text)]
                } else {
                    Vec::new()
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = extract_text_doc_uri(params) {
                    self.documents.remove(&uri);
                    vec![json_rpc_notification(
                        "textDocument/publishDiagnostics",
                        JsonValue::object([
                            ("uri", JsonValue::String(uri)),
                            ("diagnostics", JsonValue::Array(Vec::new())),
                        ]),
                    )]
                } else {
                    Vec::new()
                }
            }
            "textDocument/formatting" => {
                let req_id = id.unwrap_or(JsonValue::Null);
                let Some(uri) = extract_text_doc_uri(params) else {
                    return vec![json_rpc_error(req_id, -32602, "missing textDocument.uri")];
                };
                let Some(text) = self.documents.get(&uri) else {
                    return vec![json_rpc_response(req_id, JsonValue::Array(Vec::new()))];
                };
                match format_fermix_source(text) {
                    Ok(formatted) => {
                        let sf = SourceFile::new(&uri, text);
                        let end_pos = offset_to_lsp_pos(&sf, text.len());
                        let edit = JsonValue::object([
                            (
                                "range",
                                JsonValue::object([("start", lsp_pos(0, 0)), ("end", end_pos)]),
                            ),
                            ("newText", JsonValue::String(formatted)),
                        ]);
                        vec![json_rpc_response(req_id, JsonValue::Array(vec![edit]))]
                    }
                    Err(_) => vec![json_rpc_response(req_id, JsonValue::Array(Vec::new()))],
                }
            }
            "textDocument/documentSymbol" => {
                let req_id = id.unwrap_or(JsonValue::Null);
                let Some(uri) = extract_text_doc_uri(params) else {
                    return vec![json_rpc_error(req_id, -32602, "missing textDocument.uri")];
                };
                let Some(text) = self.documents.get(&uri) else {
                    return vec![json_rpc_response(req_id, JsonValue::Array(Vec::new()))];
                };
                let symbols = collect_document_symbols(&uri, text);
                vec![json_rpc_response(req_id, JsonValue::Array(symbols))]
            }
            "shutdown" => {
                self.shutdown_requested = true;
                vec![json_rpc_response(
                    id.unwrap_or(JsonValue::Null),
                    JsonValue::Null,
                )]
            }
            "exit" => {
                self.exit_requested = true;
                Vec::new()
            }
            other => {
                if let Some(req_id) = id {
                    vec![json_rpc_error(
                        req_id,
                        -32601,
                        &format!("Method not found: {other}"),
                    )]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

fn json_rpc_response(id: JsonValue, result: JsonValue) -> JsonValue {
    JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("id", id),
        ("result", result),
    ])
}

fn json_rpc_error(id: JsonValue, code: i64, message: &str) -> JsonValue {
    JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("id", id),
        (
            "error",
            JsonValue::object([
                ("code", JsonValue::Int(code)),
                ("message", JsonValue::String(message.to_owned())),
            ]),
        ),
    ])
}

fn json_rpc_notification(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("method", JsonValue::String(method.to_owned())),
        ("params", params),
    ])
}

fn extract_text_doc_uri(params: Option<&JsonValue>) -> Option<String> {
    params?
        .get("textDocument")?
        .get("uri")?
        .as_str()
        .map(str::to_owned)
}

fn extract_did_open(params: Option<&JsonValue>) -> Option<(String, String)> {
    let doc = params?.get("textDocument")?;
    let uri = doc.get("uri")?.as_str()?.to_owned();
    let text = doc.get("text")?.as_str()?.to_owned();
    Some((uri, text))
}

fn extract_did_change(params: Option<&JsonValue>) -> Option<(String, String)> {
    let uri = extract_text_doc_uri(params)?;
    let changes = params?.get("contentChanges")?.as_array()?;
    let last = changes.last()?;
    let text = last.get("text")?.as_str()?.to_owned();
    Some((uri, text))
}

fn build_publish_diagnostics(uri: &str, text: &str) -> JsonValue {
    let parsed = parse_named(uri, text);
    let mut diags = Vec::with_capacity(parsed.diagnostics.len());

    for d in &parsed.diagnostics {
        let range = span_to_lsp_range(&parsed.source, d.span);
        let severity = match d.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Note => 3,
        };
        diags.push(JsonValue::object([
            ("range", range),
            ("severity", JsonValue::Int(severity)),
            ("code", JsonValue::String(d.code.to_owned())),
            ("source", JsonValue::String("fermix".to_owned())),
            ("message", JsonValue::String(d.message.clone())),
        ]));
    }

    json_rpc_notification(
        "textDocument/publishDiagnostics",
        JsonValue::object([
            ("uri", JsonValue::String(uri.to_owned())),
            ("diagnostics", JsonValue::Array(diags)),
        ]),
    )
}

fn collect_document_symbols(uri: &str, text: &str) -> Vec<JsonValue> {
    let parsed = parse_named(uri, text);
    let mut out = Vec::new();
    for item in &parsed.module.items {
        if let Some(sym) = item_to_document_symbol(&parsed.source, item) {
            out.push(sym);
        }
    }
    out
}

fn item_to_document_symbol(
    source: &SourceFile,
    item: &fermix_syntax::ast::Item,
) -> Option<JsonValue> {
    // LSP SymbolKind constants:
    // Enum = 10, Interface = 11, Function = 12, Constant = 14, Struct = 23, TypeParameter = 26
    let (name, kind, sel_span, children) = match &item.kind {
        ItemKind::Struct(s) => (s.name.name.as_str(), 23, s.name.span, Vec::new()),
        ItemKind::Enum(e) => (e.name.name.as_str(), 10, e.name.span, Vec::new()),
        ItemKind::Fn(f) => (f.name.name.as_str(), 12, f.name.span, Vec::new()),
        ItemKind::Subscript(s) => (s.name.name.as_str(), 6, s.name.span, Vec::new()),
        ItemKind::Interface(i) => {
            let kids: Vec<JsonValue> = i
                .items
                .iter()
                .filter_map(|sub| item_to_document_symbol(source, sub))
                .collect();
            (i.name.name.as_str(), 11, i.name.span, kids)
        }
        ItemKind::Const(c) => (c.name.name.as_str(), 14, c.name.span, Vec::new()),
        ItemKind::TypeAlias(t) => (t.name.name.as_str(), 26, t.name.span, Vec::new()),
        ItemKind::Impl(_) | ItemKind::ComptimeBlock(_) => return None,
    };

    let mut fields = vec![
        ("name", JsonValue::String(name.to_owned())),
        ("kind", JsonValue::Int(kind)),
        ("range", span_to_lsp_range(source, item.span)),
        ("selectionRange", span_to_lsp_range(source, sel_span)),
    ];
    if !children.is_empty() {
        fields.push(("children", JsonValue::Array(children)));
    }
    Some(JsonValue::object(fields))
}

fn span_to_lsp_range(source: &SourceFile, span: Span) -> JsonValue {
    let start = offset_to_lsp_pos(source, span.start);
    let end = offset_to_lsp_pos(source, span.end.max(span.start));
    JsonValue::object([("start", start), ("end", end)])
}

fn offset_to_lsp_pos(source: &SourceFile, offset: usize) -> JsonValue {
    let lc = source.line_col(offset);
    let line_zero = lc.line.saturating_sub(1);
    let char_zero = if let Some(line_text) = source.line_text(lc.line) {
        let scalar_col = lc.column.saturating_sub(1);
        line_text
            .chars()
            .take(scalar_col)
            .map(char::len_utf16)
            .sum::<usize>()
    } else {
        lc.column.saturating_sub(1)
    };
    lsp_pos(line_zero, char_zero)
}

fn lsp_pos(line: usize, character: usize) -> JsonValue {
    JsonValue::object([
        ("line", JsonValue::Int(line as i64)),
        ("character", JsonValue::Int(character as i64)),
    ])
}
