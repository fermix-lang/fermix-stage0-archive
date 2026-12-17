use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use fermix_pkg::fmt::format_fermix_source;
use fermix_pkg::lsp::{JsonValue, LspServer, read_lsp_message, write_lsp_message};
use fermix_pkg::manifest::{Manifest, parse_manifest};
use fermix_pkg::resolver::{ResolveError, resolve_entry, resolve_project};
use fermix_syntax::ast::ItemKind;
use fermix_syntax::parse_named;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(label: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("fermix_pkg_test_{label}_{pid}_{n}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

// ============================================================================
// 1. Project Manifest (`fermix.toml`) Tests
// ============================================================================

#[test]
fn manifest_parse_valid_full() {
    let toml = r#"
# Fermix project manifest
[package]
name = "hyper-ring"
version = "0.2.1"
edition = "0.1"
entry = "src/app.fmx"

[ffi]
link_libs = [
    "pthread",
    "m", # math library
]
link_search = ["/usr/local/lib", "./vendor/lib"]
c_headers = ["include/ring.h"]

[build]
release = true
lib = false
"#;

    let m = parse_manifest(toml).expect("valid manifest");
    assert_eq!(m.package.name, "hyper-ring");
    assert_eq!(m.package.version, "0.2.1");
    assert_eq!(m.package.edition, "0.1");
    assert_eq!(m.package.entry, "src/app.fmx");
    assert_eq!(m.ffi.link_libs, vec!["pthread", "m"]);
    assert_eq!(m.ffi.link_search, vec!["/usr/local/lib", "./vendor/lib"]);
    assert_eq!(m.ffi.c_headers, vec!["include/ring.h"]);
    assert!(m.build.release);
    assert!(!m.build.lib);
}

#[test]
fn manifest_parse_minimal_defaults() {
    let toml = "[package]\nname = \"minimal\"\n";
    let m = Manifest::parse(toml).expect("minimal manifest");
    assert_eq!(m.package.name, "minimal");
    assert_eq!(m.package.version, "0.1.0");
    assert_eq!(m.package.edition, "0.1");
    assert_eq!(m.package.entry, "src/main.fmx");
    assert!(m.ffi.link_libs.is_empty());
    assert!(!m.build.release);
    assert!(!m.build.lib);
}

#[test]
fn manifest_parse_invalid_line_numbered_errors() {
    // Unknown section on line 4
    let bad_section = "[package]\nname = \"a\"\n\n[unknown]\nfoo = \"bar\"\n";
    let err = parse_manifest(bad_section).expect_err("unknown section must fail");
    assert_eq!(err.line, 4);
    assert!(err.message.contains("unknown manifest section"));

    // Type mismatch on line 5 (`release` expects bool)
    let bad_bool = "[package]\nname = \"a\"\n\n[build]\nrelease = \"yes\"\n";
    let err = parse_manifest(bad_bool).expect_err("bad bool must fail");
    assert_eq!(err.line, 5);
    assert!(err.message.contains("boolean"));

    // Missing required `name`
    let missing_name = "[package]\nversion = \"1.0.0\"\n";
    let err = parse_manifest(missing_name).expect_err("missing name must fail");
    assert!(err.message.contains("name"));

    // Duplicate key on line 3
    let dup = "[package]\nname = \"a\"\nname = \"b\"\n";
    let err = parse_manifest(dup).expect_err("duplicate key must fail");
    assert_eq!(err.line, 3);
    assert!(err.message.contains("duplicate key"));

    // Unclosed section header on line 1
    let unclosed = "[package\nname = \"a\"\n";
    let err = parse_manifest(unclosed).expect_err("unclosed header must fail");
    assert_eq!(err.line, 1);
}

// ============================================================================
// 2. Multi-File Module Resolver Tests
// ============================================================================

#[test]
fn resolver_three_module_dag_and_topological_order() {
    let root = make_temp_dir("dag3");
    let src = root.join("src");
    let util = src.join("util");
    fs::create_dir_all(&util).expect("create src/util");

    // Leaf module: src/util/ops.fmx
    fs::write(
        util.join("ops.fmx"),
        r#"
module util.ops;

pub fn scale(x: i32, factor: i32) -> i32 {
    return x * factor;
}
"#,
    )
    .expect("write ops.fmx");

    // Middle module: src/math.fmx (imports util.ops)
    fs::write(
        src.join("math.fmx"),
        r#"
module math;

import util.ops;

pub struct Vec2 {
    pub x: i32,
    pub y: i32,
}

pub fn add_scaled(a: i32, b: i32) -> i32 {
    return scale(a + b, 2);
}
"#,
    )
    .expect("write math.fmx");

    // Entry module: src/main.fmx (imports math.{Vec2, add_scaled} and util.ops)
    fs::write(
        src.join("main.fmx"),
        r#"
module main;

import math.{Vec2, add_scaled};
import util.ops;

pub fn main() -> i32 {
    let v = Vec2.{ x: 1, y: 2 };
    return add_scaled(v.x, v.y) + scale(1, 3);
}
"#,
    )
    .expect("write main.fmx");

    let resolved = resolve_project(&root, &PathBuf::from("src/main.fmx")).expect("resolve DAG");
    let names: Vec<&str> = resolved.modules.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, vec!["util.ops", "math", "main"]);

    // Verify merged unified compilation unit contains all 4 non-conflicting items in order
    let item_names: Vec<&str> = resolved
        .merged_items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Fn(f) => Some(f.name.name.as_str()),
            ItemKind::Struct(s) => Some(s.name.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(item_names, vec!["scale", "Vec2", "add_scaled", "main"]);
    assert_eq!(resolved.unified_module.items.len(), 4);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolver_detects_dependency_cycle() {
    let root = make_temp_dir("cycle");

    fs::write(
        root.join("a.fmx"),
        "module a;\nimport b;\npub fn fa() -> i32 { return 1; }\n",
    )
    .expect("write a.fmx");
    fs::write(
        root.join("b.fmx"),
        "module b;\nimport c;\npub fn fb() -> i32 { return 2; }\n",
    )
    .expect("write b.fmx");
    fs::write(
        root.join("c.fmx"),
        "module c;\nimport a;\npub fn fc() -> i32 { return 3; }\n",
    )
    .expect("write c.fmx");

    let err = resolve_entry(&root.join("a.fmx")).expect_err("cycle must error");
    match err {
        ResolveError::DependencyCycle { cycle } => {
            assert_eq!(cycle, vec!["a", "b", "c", "a"]);
        }
        other => panic!("expected DependencyCycle, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolver_missing_symbol_error() {
    let root = make_temp_dir("missing_sym");
    fs::write(
        root.join("lib.fmx"),
        "module lib;\npub fn exists() -> i32 { return 0; }\n",
    )
    .expect("write lib.fmx");
    fs::write(
        root.join("main.fmx"),
        "module main;\nimport lib.{does_not_exist};\npub fn main() -> i32 { return 0; }\n",
    )
    .expect("write main.fmx");

    let err = resolve_entry(&root.join("main.fmx")).expect_err("missing symbol must fail");
    assert!(
        matches!(err, ResolveError::SymbolNotFound { symbol, .. } if symbol == "does_not_exist")
    );

    let _ = fs::remove_dir_all(&root);
}

// ============================================================================
// 3. Deterministic Source Formatter Tests
// ============================================================================

#[test]
fn formatter_messy_code_comments_idempotence_and_reparse() {
    let messy = r#"
// Top-level file comment
module   demo.app ;


import std.core.{Slice,Option};
import   std.io;



@repr(C)
@align(16)
pub frozen struct Point{pub x:i32,pub y:i32,}
/* Block comment /* nested */ preserved */
pub enum Color{Red=1,Green=2,Blue,}
pub interface Drawable{fn draw(self:Self)->unit;}
pub fn compute(a:i32,b:i32)->i32 ! Color{
let arr=[0;16];
let neg=-a; // trailing inline comment
let mask=~b;
let sum=neg+mask*2;


if sum>0{return sum;}else{fail Color.Red;}
}
"#;

    let formatted = format_fermix_source(messy).expect("format messy source");

    // 4-space indentation, preserved comments, clean operator & brace spacing
    assert!(formatted.contains("// Top-level file comment\n"));
    assert!(formatted.contains("/* Block comment /* nested */ preserved */\n"));
    assert!(formatted.contains("// trailing inline comment\n"));
    assert!(
        formatted
            .contains("module demo.app;\n\nimport std.core.{Slice, Option};\nimport std.io;\n")
    );
    assert!(formatted.contains("pub frozen struct Point {\n    pub x: i32,\n    pub y: i32,\n}\n"));
    assert!(formatted.contains("pub fn compute(a: i32, b: i32) -> i32 ! Color {\n"));
    assert!(formatted.contains("    let arr = [0; 16];\n"));
    assert!(formatted.contains("    let neg = -a; // trailing inline comment\n"));
    assert!(formatted.contains("    let mask = ~b;\n"));
    assert!(formatted.contains("    let sum = neg + mask * 2;\n"));
    assert!(formatted.contains(
        "    if sum > 0 {\n        return sum;\n    } else {\n        fail Color.Red;\n    }\n"
    ));

    // Strict idempotence: fmt(fmt(src)) == fmt(src)
    let formatted_twice = format_fermix_source(&formatted).expect("re-format formatted source");
    assert_eq!(
        formatted, formatted_twice,
        "formatter must be strictly idempotent"
    );

    // Formatted output must re-parse with zero errors
    let reparsed = parse_named("formatted.fmx", &formatted);
    assert!(
        !reparsed.has_errors(),
        "formatted code failed to re-parse:\n{}\n---\n{}",
        reparsed.render_diagnostics_human(),
        formatted
    );
}

#[test]
fn formatter_rejects_invalid_syntax() {
    let invalid = "fn broken( { return ;";
    let err = format_fermix_source(invalid).expect_err("invalid syntax must error");
    assert!(err.contains("error["));
}

// ============================================================================
// 4. Simulated Full LSP JSON-RPC Session Test
// ============================================================================

fn frame_message(json: &JsonValue) -> Vec<u8> {
    let mut buf = Vec::new();
    write_lsp_message(&mut buf, &json.to_json_string()).expect("frame lsp message");
    buf
}

#[test]
fn lsp_full_json_rpc_session() {
    let uri = "file:///project/src/demo.fmx";

    let req_initialize = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("id", JsonValue::Int(1)),
        ("method", JsonValue::String("initialize".to_owned())),
        (
            "params",
            JsonValue::object([("processId", JsonValue::Null)]),
        ),
    ]);

    let notif_initialized = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("method", JsonValue::String("initialized".to_owned())),
        ("params", JsonValue::object(Vec::<(&str, JsonValue)>::new())),
    ]);

    // Open with a syntax error on line 1 (0-indexed line 1: missing `;` after `let x = 1`)
    let broken_src = "fn main() -> i32 {\n    let x = 1\n    return x;\n}\n";
    let notif_did_open = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        (
            "method",
            JsonValue::String("textDocument/didOpen".to_owned()),
        ),
        (
            "params",
            JsonValue::object([(
                "textDocument",
                JsonValue::object([
                    ("uri", JsonValue::String(uri.to_owned())),
                    ("languageId", JsonValue::String("fermix".to_owned())),
                    ("version", JsonValue::Int(1)),
                    ("text", JsonValue::String(broken_src.to_owned())),
                ]),
            )]),
        ),
    ]);

    // Update with valid (messy) Fermix code containing struct, enum, interface, and fn
    let valid_messy_src = "struct Vec2{x:i32,y:i32,} enum Dir{Up,Down,} interface Mover{fn step(self:Self)->i32;} fn main()->i32{let x=1+2;return x;}";
    let notif_did_change = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        (
            "method",
            JsonValue::String("textDocument/didChange".to_owned()),
        ),
        (
            "params",
            JsonValue::object([
                (
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::String(uri.to_owned())),
                        ("version", JsonValue::Int(2)),
                    ]),
                ),
                (
                    "contentChanges",
                    JsonValue::Array(vec![JsonValue::object([(
                        "text",
                        JsonValue::String(valid_messy_src.to_owned()),
                    )])]),
                ),
            ]),
        ),
    ]);

    let req_doc_symbol = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("id", JsonValue::Int(2)),
        (
            "method",
            JsonValue::String("textDocument/documentSymbol".to_owned()),
        ),
        (
            "params",
            JsonValue::object([(
                "textDocument",
                JsonValue::object([("uri", JsonValue::String(uri.to_owned()))]),
            )]),
        ),
    ]);

    let req_formatting = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("id", JsonValue::Int(3)),
        (
            "method",
            JsonValue::String("textDocument/formatting".to_owned()),
        ),
        (
            "params",
            JsonValue::object([(
                "textDocument",
                JsonValue::object([("uri", JsonValue::String(uri.to_owned()))]),
            )]),
        ),
    ]);

    let req_shutdown = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("id", JsonValue::Int(4)),
        ("method", JsonValue::String("shutdown".to_owned())),
    ]);

    let notif_exit = JsonValue::object([
        ("jsonrpc", JsonValue::String("2.0".to_owned())),
        ("method", JsonValue::String("exit".to_owned())),
    ]);

    let mut input_bytes = Vec::new();
    for msg in [
        &req_initialize,
        &notif_initialized,
        &notif_did_open,
        &notif_did_change,
        &req_doc_symbol,
        &req_formatting,
        &req_shutdown,
        &notif_exit,
    ] {
        input_bytes.extend_from_slice(&frame_message(msg));
    }

    let mut reader = Cursor::new(input_bytes);
    let mut output_bytes = Vec::new();
    let mut server = LspServer::new();
    server
        .run(&mut reader, &mut output_bytes)
        .expect("run lsp session");
    assert!(server.is_initialized());
    assert!(server.is_shutdown());

    // Decode all framed responses & notifications from output_bytes
    let mut out_reader = Cursor::new(output_bytes);
    let mut messages = Vec::new();
    while let Some(raw) = read_lsp_message(&mut out_reader).expect("read lsp response") {
        messages.push(JsonValue::parse(&raw).expect("parse lsp response json"));
    }

    // Expected 6 outgoing messages:
    // 0: initialize response (id=1)
    // 1: publishDiagnostics for didOpen (with syntax error)
    // 2: publishDiagnostics for didChange (empty diagnostics)
    // 3: documentSymbol response (id=2)
    // 4: formatting response (id=3)
    // 5: shutdown response (id=4)
    assert_eq!(
        messages.len(),
        6,
        "unexpected outgoing LSP message count: {messages:?}"
    );

    // 0: initialize
    assert_eq!(messages[0].get("id").and_then(JsonValue::as_i64), Some(1));
    let caps = messages[0]
        .get("result")
        .and_then(|r| r.get("capabilities"))
        .expect("capabilities");
    assert_eq!(
        caps.get("documentFormattingProvider")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("documentSymbolProvider")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    // 1: publishDiagnostics after didOpen (syntax error)
    assert_eq!(
        messages[1].get("method").and_then(JsonValue::as_str),
        Some("textDocument/publishDiagnostics")
    );
    let open_diags = messages[1]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    assert!(
        !open_diags.is_empty(),
        "expected syntax error diagnostic on didOpen"
    );
    let first_start_line = open_diags[0]
        .get("range")
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("line"))
        .and_then(JsonValue::as_i64)
        .expect("0-indexed line");
    assert!(
        first_start_line >= 1,
        "expected 0-indexed error line >= 1, got {first_start_line}"
    );

    // 2: publishDiagnostics after didChange (valid code -> 0 diagnostics)
    assert_eq!(
        messages[2].get("method").and_then(JsonValue::as_str),
        Some("textDocument/publishDiagnostics")
    );
    let change_diags = messages[2]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    assert!(
        change_diags.is_empty(),
        "valid code should clear diagnostics"
    );

    // 3: documentSymbol (struct Vec2, enum Dir, interface Mover, fn main)
    assert_eq!(messages[3].get("id").and_then(JsonValue::as_i64), Some(2));
    let syms = messages[3]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("symbols array");
    let sym_pairs: Vec<(&str, i64)> = syms
        .iter()
        .map(|s| {
            (
                s.get("name").and_then(JsonValue::as_str).unwrap_or(""),
                s.get("kind").and_then(JsonValue::as_i64).unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(
        sym_pairs,
        vec![("Vec2", 23), ("Dir", 10), ("Mover", 11), ("main", 12)]
    );

    // 4: formatting
    assert_eq!(messages[4].get("id").and_then(JsonValue::as_i64), Some(3));
    let edits = messages[4]
        .get("result")
        .and_then(JsonValue::as_array)
        .expect("text edits array");
    assert_eq!(edits.len(), 1);
    let new_text = edits[0]
        .get("newText")
        .and_then(JsonValue::as_str)
        .expect("formatted text");
    assert_eq!(new_text, format_fermix_source(valid_messy_src).unwrap());

    // 5: shutdown
    assert_eq!(messages[5].get("id").and_then(JsonValue::as_i64), Some(4));
    assert_eq!(messages[5].get("result"), Some(&JsonValue::Null));
}

#[test]
fn formatter_adr11_syntax_unification_and_where_parens() {
    let messy = r#"
module adr11.fmt_test;
enum Color{Red,Rgb(i32,i32,i32)}
fn helper[T](p:*u8,q:*var u8,x:T)->*u8 using(Mem) where requires (x>0),static requires ((x+1)>0),requires (x>0)&&(x<10){
let c=Color.Rgb(1,2,3);
let y=id.[i32](x);
let z=fallible() catch e=>e+1;
let w=fallible() catch 0;
raw(Mem){return p;}
}
"#;
    let formatted = format_fermix_source(messy).expect("format ADR-11 source");
    let formatted_again = format_fermix_source(&formatted).expect("re-format ADR-11 source");
    assert_eq!(
        formatted, formatted_again,
        "ADR-11 formatting must be idempotent"
    );

    assert!(
        formatted.contains("p: *u8, q: *var u8"),
        "got:\n{formatted}"
    );
    assert!(formatted.contains("-> *u8"), "got:\n{formatted}");
    assert!(
        formatted.contains(
            "where requires x > 0, static requires (x + 1) > 0, requires (x > 0) && (x < 10)"
        ),
        "got:\n{formatted}"
    );
    assert!(
        formatted.contains("Color.Rgb(1, 2, 3);"),
        "got:\n{formatted}"
    );
    assert!(formatted.contains("id.[i32](x);"), "got:\n{formatted}");
    assert!(
        formatted.contains("fallible() catch e => e + 1;"),
        "got:\n{formatted}"
    );
    assert!(
        formatted.contains("fallible() catch 0;"),
        "got:\n{formatted}"
    );
    assert!(formatted.contains("raw(Mem) {"), "got:\n{formatted}");
}

#[test]
fn formatter_p05_struct_literals_and_unified_attributes() {
    let messy = r#"
@repr(C)
@align(64)
frozen struct Reg{x:u32,y:u32}
@section(".text.boot")
@interrupt
fn boot()->Reg{
let a:Reg=Reg.{x:1,y:2};
let b:Reg=.{x:a.x,y:a.y};
return .{x:b.x,y:b.y};
}
"#;
    let formatted = format_fermix_source(messy).expect("format P0.5 source");
    let formatted_again = format_fermix_source(&formatted).expect("re-format P0.5 source");
    assert_eq!(
        formatted, formatted_again,
        "P0.5 formatting must be idempotent"
    );
    assert!(formatted.contains("@repr(C)\n"), "got:\n{formatted}");
    assert!(formatted.contains("@align(64)\n"), "got:\n{formatted}");
    assert!(
        formatted.contains("@section(\".text.boot\")\n"),
        "got:\n{formatted}"
    );
    assert!(formatted.contains("@interrupt\n"), "got:\n{formatted}");
    assert!(formatted.contains("Reg.{"), "got:\n{formatted}");
    assert!(formatted.contains("= .{"), "got:\n{formatted}");
    assert!(formatted.contains("return .{"), "got:\n{formatted}");
}
