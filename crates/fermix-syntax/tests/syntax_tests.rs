use fermix_syntax::ast::*;
use fermix_syntax::{LineCol, SourceFile, TokenKind, lex, parse, parse_named};

#[test]
fn lexer_spans_and_line_columns_with_utf8() {
    let src = "let s = \"你好\";\n// comment\nlet x = 0xFF_u32 + 3.14f64;\nlet r = 0..10;";
    let sf = SourceFile::new("utf8.fmx", src);
    let lexed = lex(src);
    assert!(
        lexed.diagnostics.is_empty(),
        "unexpected lex errors: {:?}",
        lexed.diagnostics
    );

    // Check `0xFF_u32` token span & line/col
    let hex_tok = lexed
        .tokens
        .iter()
        .find(|t| matches!(&t.kind, TokenKind::IntLit(v) if v == "0xFF_u32"))
        .expect("hex token");
    assert_eq!(sf.slice(hex_tok.span), "0xFF_u32");
    assert_eq!(
        sf.line_col(hex_tok.span.start),
        LineCol { line: 3, column: 9 }
    );

    // Check `0..10` is lexed as IntLit("0"), DotDot, IntLit("10"), not FloatLit
    let kinds: Vec<&TokenKind> = lexed.tokens.iter().map(|t| &t.kind).collect();
    let dotdot_pos = kinds
        .iter()
        .position(|k| matches!(k, TokenKind::DotDot))
        .expect("DotDot token");
    assert_eq!(kinds[dotdot_pos - 1], &TokenKind::IntLit("0".to_owned()));
    assert_eq!(kinds[dotdot_pos + 1], &TokenKind::IntLit("10".to_owned()));
}

#[test]
fn lexer_nested_comments_and_errors() {
    let src = "/* outer /* inner */ still outer */ let a = 1; /* unclosed";
    let lexed = lex(src);
    assert_eq!(lexed.diagnostics.len(), 1);
    assert_eq!(lexed.diagnostics[0].code, "E0001");
    assert!(matches!(lexed.tokens[0].kind, TokenKind::KwLet));
}

#[test]
fn parse_memory_fermix_style() {
    let src = r#"
module std.memory;

import std.core.{Slice, Option};

pub enum AllocError {
    OutOfMemory,
    InvalidAlignment,
}

pub interface Allocator {
    fn alloc(inout self: Self, size: usize, align: usize) -> *var u8 ! AllocError
        where requires align > 0, requires (align & (align - 1)) == 0;
    fn dealloc(inout self: Self, ptr: *var u8, size: usize) -> unit;
}

@align(64)
pub frozen struct Arena {
    pub base: *var u8,
    pub cap: usize,
    pub offset: usize,
}

impl Allocator for Arena {
    fn alloc(inout self: Arena, size: usize, align: usize) -> *var u8 ! AllocError
        where requires align > 0
    {
        let mask = align - 1;
        let aligned = (self.offset + mask) & ~mask;
        if aligned + size > self.cap {
            fail AllocError.OutOfMemory;
        }
        self.offset = aligned + size;
        raw(Mem) {
            return self.base;
        }
    }

    fn dealloc(inout self: Arena, ptr: *var u8, size: usize) -> unit {
        let _ = (ptr, size);
    }
}

pub fn transfer_buffer(sink buf: Slice[u8], inout dst: Arena) -> usize ! AllocError
    using(inout alloc: Arena)
    where requires buf.len > 0, ensures result >= 0
{
    defer {
        dst.offset = 0;
    }
    let ptr = alloc.alloc(buf.len, 16)?;
    let _ = ptr;
    return buf.len;
}
"#;

    let res = parse_named("memory.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    let m = res.module.module_decl.as_ref().expect("module decl");
    assert!(!m.is_export);
    assert_eq!(m.path.len(), 2);
    assert_eq!(res.module.imports.len(), 1);
    assert_eq!(res.module.items.len(), 5);

    // Verify frozen struct layout modifier
    match &res.module.items[2].kind {
        ItemKind::Struct(s) => {
            assert_eq!(s.layout, LayoutModifier::Frozen);
            assert_eq!(s.name.name, "Arena");
            assert_eq!(s.fields.len(), 3);
        }
        other => panic!("expected Struct, got {other:?}"),
    }

    // Verify transfer_buffer modes, error type, using, where
    match &res.module.items[4].kind {
        ItemKind::Fn(f) => {
            assert_eq!(f.params[0].mode, ParamMode::Sink);
            assert_eq!(f.params[1].mode, ParamMode::Inout);
            assert!(f.error_type.is_some());
            assert_eq!(f.using_clause.len(), 1);
            assert_eq!(f.using_clause[0].mode, ParamMode::Inout);
            assert_eq!(f.where_clause.len(), 2);
        }
        other => panic!("expected Fn, got {other:?}"),
    }
}

#[test]
fn parse_io_ring_fermix_style() {
    let src = r#"
module sys.io_ring;

import std.memory.{Allocator, Arena};

pub frozen enum IoError {
    WouldBlock = 11,
    Interrupted = 4,
    Closed,
}

@repr(C)
@align(64)
pub frozen struct SubmissionEntry {
    pub opcode: u8,
    pub flags: u8,
    pub fd: i32,
    pub addr: u64,
    pub len: u32,
    pub user_data: u64,
}

pub resilient struct IoRing {
    sq_head: u32,
    sq_tail: u32,
    capacity: u32,
}

pub fn submit_read(
    fd: i32,
    inout buf: [u8],
) -> u64 ! IoError
    using(inout ring: IoRing, alloc: Allocator)
    where requires fd >= 0
{
    let sqe = SubmissionEntry.{
        opcode: 1u8,
        flags: 0u8,
        fd: fd,
        addr: 0u64,
        len: buf.len as u32,
        user_data: 42u64,
    };
    let res = ring.enqueue(sink sqe) catch err => {
        match err {
            IoError.WouldBlock => return 0u64,
            IoError.Interrupted | IoError.Closed => fail err,
        }
    };
    return res;
}

pub fn run_loop(inout ring: IoRing, arena: Arena, fd: i32, inout buf: [u8]) -> u64 ! IoError {
    with(inout ring = ring, alloc = arena) {
        let n = submit_read(fd, inout buf)?;
        return n;
    }
}
"#;

    let res = parse_named("io_ring.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 5);

    match &res.module.items[2].kind {
        ItemKind::Struct(s) => {
            assert_eq!(s.layout, LayoutModifier::Resilient);
            assert_eq!(s.name.name, "IoRing");
        }
        other => panic!("expected resilient struct, got {other:?}"),
    }
}

#[test]
fn parse_comptime_dod_fermix_style() {
    let src = r#"
module game.comptime_dod;

pub frozen struct Particle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
}

pub comptime const MAX_PARTICLES: usize = 1024;

pub comptime fn soa_stride(comptime T: Type, comptime count: usize) -> usize {
    var total: usize = 0;
    comptime for field in @fields(T) {
        comptime if field.size > 0 {
            total += field.size * count;
        }
    }
    return total;
}

pub comptime type ParticlePool = SoA[Particle, 1024];

comptime {
    let bytes = soa_stride(Particle, MAX_PARTICLES);
    let _ = @size_of.[Particle]();
    let _ = bytes;
}

pub fn step_particles(inout pool: ParticlePool, dt: f32) -> unit {
    for i in 0..MAX_PARTICLES {
        pool.x[i] += pool.vx[i] * dt;
        pool.y[i] += pool.vy[i] * dt;
    }
}
"#;

    let res = parse_named("comptime_dod.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 6);

    match &res.module.items[2].kind {
        ItemKind::Fn(f) => {
            assert!(f.is_comptime);
            assert_eq!(f.params[0].mode, ParamMode::Comptime);
            assert_eq!(f.params[1].mode, ParamMode::Comptime);
        }
        other => panic!("expected comptime fn, got {other:?}"),
    }
    assert!(matches!(
        res.module.items[4].kind,
        ItemKind::ComptimeBlock(_)
    ));
}

#[test]
fn parse_abi_boundary_fermix_style() {
    let src = r#"
export module fermix.net.v1 abi("1.0");

import std.io.{IoError};

@repr(C)
pub frozen struct PacketHeader {
    pub version: u16,
    pub flags: u16,
    pub payload_len: u32,
}

pub resilient struct ConnectionConfig {
    pub timeout_ms: u32,
    pub keepalive: bool,
}

pub interface Transport {
    type Handle;
    fn send(inout self: Self, header: PacketHeader, payload: [u8]) -> usize ! IoError;
}

export abi("1.0") fn init_connection(cfg: ConnectionConfig) -> u64 ! IoError
    where requires cfg.timeout_ms > 0
{
    let hdr = PacketHeader.{
        version: 1u16,
        flags: 0u16,
        payload_len: 0u32,
    };
    return hdr.version as u64;
}
"#;

    let res = parse_named("abi_boundary.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    let m = res.module.module_decl.as_ref().expect("export module decl");
    assert!(m.is_export);
    assert_eq!(m.abi.as_ref().expect("abi").value, "1.0");
    assert_eq!(res.module.items.len(), 4);

    match &res.module.items[3].vis {
        Visibility::Export { abi, .. } => {
            assert_eq!(abi.as_ref().expect("fn abi").value, "1.0");
        }
        other => panic!("expected Export visibility, got {other:?}"),
    }
}

#[test]
fn parser_error_recovery_and_diagnostics() {
    let src = r#"
fn broken(x: i32) -> i32 {
    let a = 1 + 2
    let b = a * 3;
    return b;
}

fn intact(inout v: i32) -> unit {
    v += 1;
}
"#;

    let res = parse_named("broken.fmx", src);
    assert!(res.has_errors(), "expected missing semicolon error");
    assert_eq!(res.diagnostics.len(), 1);
    assert_eq!(res.diagnostics[0].code, "E0101");

    // Both functions should still be recovered in the AST
    assert_eq!(res.module.items.len(), 2);
    match &res.module.items[1].kind {
        ItemKind::Fn(f) => assert_eq!(f.name.name, "intact"),
        other => panic!("expected intact fn, got {other:?}"),
    }

    // Human-readable output includes file:line:col and caret
    let human = res.render_diagnostics_human();
    assert!(human.contains("error[E0101]"));
    assert!(human.contains("broken.fmx:4:5"));
    assert!(human.contains('^'));

    // Deterministic JSON output is valid and reproducible
    let json1 = res.render_diagnostics_json();
    let json2 = res.render_diagnostics_json();
    assert_eq!(json1, json2);
    assert!(json1.starts_with(
        "{\"file\":\"broken.fmx\",\"diagnostics\":[{\"code\":\"E0101\",\"severity\":\"error\""
    ));
    assert!(json1.contains("\"start_line\":4,\"start_col\":5"));
}

#[test]
fn parser_recovers_from_multiple_top_level_errors() {
    let src = r#"
frozen fn bad_layout() {}

struct OkStruct {
    x: i32,
}

resilient type BadResilient = i32;

fn after_errors() -> unit {
    return;
}
"#;

    let res = parse(src);
    assert!(
        res.diagnostics.len() >= 2,
        "expected at least 2 errors, got {:?}",
        res.diagnostics
    );

    // Ensure valid items between and after errors are still parsed
    let fn_names: Vec<&str> = res
        .module
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Fn(f) => Some(f.name.name.as_str()),
            _ => None,
        })
        .collect();
    assert!(fn_names.contains(&"after_errors"), "got fns: {fn_names:?}");

    let struct_names: Vec<&str> = res
        .module
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Struct(s) => Some(s.name.name.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        struct_names.contains(&"OkStruct"),
        "got structs: {struct_names:?}"
    );
}

#[test]
fn parse_operator_precedence_and_ranges() {
    let src = r#"
fn math(a: i32, b: i32, c: i32) -> bool {
    let x = a + b * c;
    let y = (a + b) * c;
    let slice_head = arr[..10];
    let slice_tail = arr[1..];
    let slice_inc = 0..=10;
    let _ = (y, slice_head, slice_tail, slice_inc);
    return x == 10 && a < b || c != 0;
}
"#;
    let res = parse(src);
    assert!(
        !res.has_errors(),
        "unexpected errors:\n{}",
        res.render_diagnostics_human()
    );
    let ItemKind::Fn(f) = &res.module.items[0].kind else {
        panic!("expected fn");
    };
    let body = f.body.as_ref().expect("body");
    let StmtKind::Let { value, .. } = &body.stmts[0].kind else {
        panic!("expected let");
    };
    // `a + b * c` must parse as `a + (b * c)`
    match &value.kind {
        ExprKind::Binary {
            op: BinaryOp::Add,
            rhs,
            ..
        } => {
            assert!(matches!(
                rhs.kind,
                ExprKind::Binary {
                    op: BinaryOp::Mul,
                    ..
                }
            ));
        }
        other => panic!("expected Add(_, Mul(..)), got {other:?}"),
    }
}

#[test]
fn parse_fn_types_where_bounds_and_match_patterns() {
    let src = r#"
pub type Handler = fn(inout [u8], sink u64) -> usize ! IoError using(Allocator);

pub fn process[T, comptime N: usize](items: [T; N], cb: Handler) -> usize
    where T: Copy + Eq, requires N > 0
{
    match N {
        0 => 0,
        1..=8 => 1,
        n if n > 8 => n,
        _ => 0,
    }
}
"#;
    let res = parse(src);
    assert!(
        !res.has_errors(),
        "unexpected errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 2);

    let ItemKind::TypeAlias(ta) = &res.module.items[0].kind else {
        panic!("expected type alias");
    };
    let Some(ty) = &ta.ty else {
        panic!("expected aliased type");
    };
    match &ty.kind {
        TypeKind::Fn {
            params,
            ret_type,
            error_type,
            using_clause,
        } => {
            assert_eq!(params.len(), 2);
            assert_eq!(params[0].mode, ParamMode::Inout);
            assert_eq!(params[1].mode, ParamMode::Sink);
            assert!(ret_type.is_some());
            assert!(error_type.is_some());
            assert_eq!(using_clause.len(), 1);
        }
        other => panic!("expected Fn type, got {other:?}"),
    }

    let ItemKind::Fn(f) = &res.module.items[1].kind else {
        panic!("expected fn");
    };
    assert_eq!(f.where_clause.len(), 2);
    assert!(matches!(
        f.where_clause[0],
        WherePredicate::TypeBound { .. }
    ));
    assert!(matches!(f.where_clause[1], WherePredicate::Requires { .. }));
}

#[test]
fn json_diagnostics_escape_special_characters() {
    let src = "let s = \"unterminated\nlet x = 1;";
    let res = parse_named("dir\\file\"name.fmx", src);
    assert!(res.has_errors());
    let json = res.render_diagnostics_json();
    assert!(json.contains("\"file\":\"dir\\\\file\\\"name.fmx\""));
    assert!(json.contains("\"code\":\"E0002\""));
}

#[test]
fn parse_extern_c_and_export_c_functions() {
    let src = r#"
module ffi.demo;

extern "C" fn hypot(x: f64, y: f64) -> f64;
pub extern "C" fn c_swap(inout a: i64, inout b: i64) using (FFI);

export "C" fn fermix_add(a: i64, b: i64) -> i64 {
    return a + b;
}
"#;
    let res = parse_named("ffi_demo.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 3);

    // 1. extern "C" fn hypot
    let item0 = &res.module.items[0];
    assert!(item0.is_extern_c());
    assert_eq!(item0.extern_abi(), Some("C"));
    assert!(!item0.is_export_c());
    match &item0.kind {
        ItemKind::Fn(f) => {
            assert_eq!(f.name.name, "hypot");
            assert_eq!(f.params.len(), 2);
            assert!(f.ret_type.is_some());
            assert!(f.body.is_none());
            assert!(f.using_clause.is_empty());
        }
        other => panic!("expected Fn, got {other:?}"),
    }

    // 2. pub extern "C" fn c_swap with inout and using (FFI)
    let item1 = &res.module.items[1];
    assert!(matches!(item1.vis, Visibility::Pub(_)));
    assert!(item1.is_extern_c());
    match &item1.kind {
        ItemKind::Fn(f) => {
            assert_eq!(f.name.name, "c_swap");
            assert_eq!(f.params.len(), 2);
            assert_eq!(f.params[0].mode, ParamMode::Inout);
            assert_eq!(f.params[1].mode, ParamMode::Inout);
            assert_eq!(f.using_clause.len(), 1);
            assert!(f.body.is_none());
        }
        other => panic!("expected Fn, got {other:?}"),
    }

    // 3. export "C" fn fermix_add
    let item2 = &res.module.items[2];
    assert!(item2.is_export_c());
    assert_eq!(item2.export_abi(), Some("C"));
    assert!(!item2.is_extern_c());
    match &item2.kind {
        ItemKind::Fn(f) => {
            assert_eq!(f.name.name, "fermix_add");
            assert!(f.body.is_some());
        }
        other => panic!("expected Fn, got {other:?}"),
    }
}

#[test]
fn parse_extern_c_rejects_function_body() {
    let src = r#"
extern "C" fn bad_extern(x: i32) -> i32 {
    return x;
}

extern "C" fn ok_extern(x: i32) -> i32;
"#;
    let res = parse_named("bad_extern.fmx", src);
    assert!(res.has_errors(), "expected error for extern fn with body");
    assert!(res.diagnostics.iter().any(|d| d.code == "E0113"));
    assert_eq!(res.module.items.len(), 2);
    assert!(res.module.items[1].is_extern_c());
}

#[test]
fn parse_v02_subscript_yield_static_contracts_and_must_use() {
    let src = r#"
module v02_syntax;

@must_use
fn alloc_token(n: i64) -> i64
    where static requires n > 0, static ensures result >= 0
{
    return n;
}

subscript read_elem(buf: [i64; 4], idx: usize) -> i64
    where static requires idx < 4
{
    yield buf[idx];
}

subscript write_elem(inout buf: [i64; 4], idx: usize) -> inout i64
    where requires idx < 4
{
    yield inout buf[idx];
}
"#;
    let res = parse_named("v02_syntax.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 3);
    assert!(res.module.items[0].is_must_use());
    match &res.module.items[0].kind {
        ItemKind::Fn(f) => {
            assert_eq!(f.where_clause.len(), 2);
            assert!(matches!(
                f.where_clause[0],
                WherePredicate::StaticRequires { .. }
            ));
            assert!(matches!(
                f.where_clause[1],
                WherePredicate::StaticEnsures { .. }
            ));
        }
        other => panic!("expected Fn, got {other:?}"),
    }
    match &res.module.items[1].kind {
        ItemKind::Subscript(s) => {
            assert_eq!(s.name.name, "read_elem");
            assert_eq!(s.yield_mode, ParamMode::Let);
            assert!(matches!(
                s.where_clause[0],
                WherePredicate::StaticRequires { .. }
            ));
        }
        other => panic!("expected Subscript, got {other:?}"),
    }
    match &res.module.items[2].kind {
        ItemKind::Subscript(s) => {
            assert_eq!(s.name.name, "write_elem");
            assert_eq!(s.yield_mode, ParamMode::Inout);
        }
        other => panic!("expected Subscript, got {other:?}"),
    }
}

#[test]
fn parse_adr11_surface_syntax_unification() {
    let src = r#"
module adr11.demo;

enum Shape {
    Circle(i32),
    Unit,
}

fn id[T](x: T) -> T {
    return x;
}

fn pair[T, U](a: T, b: U) -> T {
    return a;
}

fn ptr_demo(ro: *u8, rw: *var u8) -> *u8
    using(Mem)
    where requires true, static requires 1 > 0
{
    let unsafe = 1;
    let mut = 2;
    let _ = unsafe + mut;
    raw(Mem) {
        return ro;
    }
}

fn catch_and_enum(arr: [i32; 3], s: Shape) -> i32 {
    let a = id.[i32](arr[0]);
    let b = pair.[i32, bool](a, true);
    let c = Shape.Circle(5);
    let u = Shape.Unit;
    let _ = (b, c, u);
    let v1 = fallible() catch 42;
    let v2 = fallible() catch e => e + 1;
    let v3 = fallible() catch err => {
        return err;
    };
    let _ = (v1, v2, v3);
    match s {
        Shape.Circle(r) => r,
        Shape.Unit => 0,
    }
}
"#;
    let res = parse_named("adr11.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected ADR-11 parse errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 5);

    // Check `*u8` vs `*var u8` in ptr_demo
    let ItemKind::Fn(ptr_fn) = &res.module.items[3].kind else {
        panic!("expected ptr_demo fn");
    };
    assert!(matches!(
        ptr_fn.params[0].ty.kind,
        TypeKind::RawPtr { is_mut: false, .. }
    ));
    assert!(matches!(
        ptr_fn.params[1].ty.kind,
        TypeKind::RawPtr { is_mut: true, .. }
    ));
    assert!(matches!(
        ptr_fn.ret_type.as_ref().expect("ret").kind,
        TypeKind::RawPtr { is_mut: false, .. }
    ));

    // Check bare `raw { ... }` parses with empty caps (for checker E2006)
    let bare = parse("fn f() { raw { let x = 1; } }");
    assert!(!bare.has_errors(), "bare raw block should parse for E2006");
    let ItemKind::Fn(bf) = &bare.module.items[0].kind else {
        panic!("expected fn");
    };
    let body = bf.body.as_ref().expect("body");
    let raw_expr = body
        .tail
        .as_deref()
        .or_else(|| match &body.stmts[0].kind {
            StmtKind::Expr { expr, .. } => Some(expr),
            _ => None,
        })
        .expect("raw expr");
    assert!(matches!(
        &raw_expr.kind,
        ExprKind::Raw { caps, .. } if caps.is_empty()
    ));

    // Check retired `unsafe fn` is rejected
    let old_unsafe_fn = parse("unsafe fn bad() {}");
    assert!(old_unsafe_fn.has_errors(), "unsafe fn must be rejected");

    // Check retired `::` is rejected in expressions and patterns
    let old_sep = parse("fn bad() { let x = Shape::Circle(1); }");
    assert!(old_sep.has_errors(), ":: path separator must be rejected");
}

#[test]
fn parse_adr12_parallel_reserved_keyword_and_scoped_concurrency() {
    // S1: `parallel` is lexed as a reserved keyword (`TokenKind::KwParallel`).
    let lexed = lex("parallel { a = 1; }");
    assert!(lexed.diagnostics.is_empty());
    assert_eq!(lexed.tokens[0].kind, TokenKind::KwParallel);

    // S1: Using `parallel` as a variable identifier is rejected.
    let bad = parse("fn bad() { let parallel: i64 = 10; }");
    assert!(
        bad.has_errors(),
        "`parallel` is a reserved keyword and must not be allowed as an identifier"
    );

    let src = r#"
fn worker() -> i64 using(Spawn) {
    let factor: i64 = 10;
    var a: i64 = 0;
    var b: i64 = 0;
    parallel {
        {
            let t: i64 = factor + 1;
            a = t * 2;
        }
        {
            b = factor * 3;
        }
    }
    parallel {
        a += 5;
        b += 7;
    }
    return a + b;
}
"#;
    let res = parse(src);
    assert!(
        !res.has_errors(),
        "parallel syntax should parse cleanly, got: {:?}",
        res.diagnostics
    );
    let ItemKind::Fn(f) = &res.module.items[0].kind else {
        panic!("expected fn item");
    };
    let body = f.body.as_ref().expect("fn body");
    // stmts: let factor, var a, var b, parallel (blocks), parallel (stmts), return
    assert_eq!(body.stmts.len(), 6);
    for idx in [3usize, 4usize] {
        let StmtKind::Expr { expr, .. } = &body.stmts[idx].kind else {
            panic!("expected parallel expr stmt at index {idx}");
        };
        let ExprKind::BuiltinCall { name, args, .. } = &expr.kind else {
            panic!("expected BuiltinCall(parallel) at index {idx}");
        };
        assert_eq!(name.name, "parallel");
        assert_eq!(args.len(), 2, "expected 2 branches at index {idx}");
        assert!(matches!(args[0].expr.kind, ExprKind::Block(_)));
        assert!(matches!(args[1].expr.kind, ExprKind::Block(_)));
    }
}

#[test]
fn parse_array_literals_and_repeat_initializers() {
    let src = r#"
fn init_arrays() -> i64 {
    let k: [i64; 4] = [10, 20, 30, 40];
    let trailing: [i32; 2] = [1, 2,];
    let empty: [u8; 0] = [];
    var w: [i64; 64] = [0; 64];
    let sevens: [i64; 16] = [7; 16];
    return k[0] + w[0] + sevens[0];
}
"#;
    let res = parse_named("arrays.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    let ItemKind::Fn(f) = &res.module.items[0].kind else {
        panic!("expected fn item");
    };
    let body = f.body.as_ref().expect("fn body");
    assert_eq!(body.stmts.len(), 6);

    match &body.stmts[0].kind {
        StmtKind::Let { value, .. } => match &value.kind {
            ExprKind::ArrayLit(elems) => assert_eq!(elems.len(), 4),
            other => panic!("expected ArrayLit(4), got {other:?}"),
        },
        other => panic!("expected let, got {other:?}"),
    }
    match &body.stmts[1].kind {
        StmtKind::Let { value, .. } => match &value.kind {
            ExprKind::ArrayLit(elems) => assert_eq!(elems.len(), 2),
            other => panic!("expected ArrayLit(2) with trailing comma, got {other:?}"),
        },
        other => panic!("expected let, got {other:?}"),
    }
    match &body.stmts[2].kind {
        StmtKind::Let { value, .. } => match &value.kind {
            ExprKind::ArrayLit(elems) => assert!(elems.is_empty()),
            other => panic!("expected empty ArrayLit, got {other:?}"),
        },
        other => panic!("expected let, got {other:?}"),
    }
    match &body.stmts[3].kind {
        StmtKind::Var { value, .. } => match &value.kind {
            ExprKind::ArrayRepeat { .. } => {}
            other => panic!("expected ArrayRepeat, got {other:?}"),
        },
        other => panic!("expected var, got {other:?}"),
    }
    match &body.stmts[4].kind {
        StmtKind::Let { value, .. } => match &value.kind {
            ExprKind::ArrayRepeat { .. } => {}
            other => panic!("expected ArrayRepeat, got {other:?}"),
        },
        other => panic!("expected let, got {other:?}"),
    }
}

#[test]
fn parse_string_path_imports_alongside_dotted_imports() {
    let src = r#"
module demo.imports;

import "../crates/fermix-std/std/sync.fmx";
import "../crates/fermix-std/std/collections.fmx";
import std.io;

fn main() -> i32 {
    return 0;
}
"#;
    let res = parse_named("imports_test.fmx", src);
    assert!(
        !res.has_errors(),
        "unexpected parse errors:\n{}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.imports.len(), 3);
    assert_eq!(
        res.module.imports[0]
            .file_path
            .as_ref()
            .map(|s| s.value.as_str()),
        Some("../crates/fermix-std/std/sync.fmx")
    );
    assert_eq!(
        res.module.imports[1]
            .file_path
            .as_ref()
            .map(|s| s.value.as_str()),
        Some("../crates/fermix-std/std/collections.fmx")
    );
    assert!(res.module.imports[2].file_path.is_none());
    assert_eq!(res.module.imports[2].path.len(), 2);
}

#[test]
fn parse_s2_multi_capability_raw_blocks() {
    let src = r#"
fn kernel_io() -> i64 using(Mem, Asm) {
    raw(Mem, Asm) {
        let x: i64 = 1;
    }
    let y: i64 = raw(Mem, Asm,) { 42 };
    return y;
}
"#;
    let res = parse(src);
    assert!(
        !res.has_errors(),
        "multi-capability raw blocks should parse cleanly, got: {:?}",
        res.diagnostics
    );
    let ItemKind::Fn(f) = &res.module.items[0].kind else {
        panic!("expected fn item");
    };
    let body = f.body.as_ref().expect("fn body");
    let StmtKind::Expr { expr, .. } = &body.stmts[0].kind else {
        panic!("expected raw stmt");
    };
    let ExprKind::Raw { caps, .. } = &expr.kind else {
        panic!("expected ExprKind::Raw");
    };
    let names: Vec<&str> = caps.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["Mem", "Asm"]);

    let StmtKind::Let { value, .. } = &body.stmts[1].kind else {
        panic!("expected let stmt");
    };
    let ExprKind::Raw { caps: caps2, .. } = &value.kind else {
        panic!("expected ExprKind::Raw with trailing comma");
    };
    let names2: Vec<&str> = caps2.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names2, vec!["Mem", "Asm"]);
}

#[test]
fn parse_s3_catch_precedence_and_right_associativity() {
    let src = r#"
fn catch_prec() {
    let c1 = a() catch b() catch 0;
    let c2 = a() as i64 catch 0;
    let c3 = a() catch err => err + 1;
    let c4 = a() == 1 catch false;
    let c5 = a() || b() catch false;
    var x: i64 = 0;
    x = a() catch 0;
}
"#;
    let res = parse(src);
    assert!(
        !res.has_errors(),
        "catch precedence cases should parse cleanly, got: {:?}",
        res.diagnostics
    );
    let ItemKind::Fn(f) = &res.module.items[0].kind else {
        panic!("expected fn item");
    };
    let stmts = &f.body.as_ref().expect("fn body").stmts;

    // 1. Right-associative: `a() catch (b() catch 0)`
    let StmtKind::Let { value: c1, .. } = &stmts[0].kind else {
        panic!("expected let c1");
    };
    let ExprKind::Catch {
        expr: c1_lhs,
        err_binding: c1_bind,
        handler: c1_rhs,
    } = &c1.kind
    else {
        panic!("expected outer Catch for c1, got: {:?}", c1.kind);
    };
    assert!(c1_bind.is_none());
    assert!(matches!(c1_lhs.kind, ExprKind::Call { .. }));
    assert!(
        matches!(c1_rhs.kind, ExprKind::Catch { .. }),
        "catch must be right-associative: expected inner Catch on RHS, got: {:?}",
        c1_rhs.kind
    );

    // 2. Lower than `as`: `(a() as i64) catch 0`
    let StmtKind::Let { value: c2, .. } = &stmts[1].kind else {
        panic!("expected let c2");
    };
    let ExprKind::Catch { expr: c2_lhs, .. } = &c2.kind else {
        panic!("expected Catch for c2, got: {:?}", c2.kind);
    };
    assert!(
        matches!(c2_lhs.kind, ExprKind::Cast { .. }),
        "`as` must bind tighter than `catch`, got LHS: {:?}",
        c2_lhs.kind
    );

    // 3. `a() catch err => err + 1`
    let StmtKind::Let { value: c3, .. } = &stmts[2].kind else {
        panic!("expected let c3");
    };
    let ExprKind::Catch {
        err_binding: c3_bind,
        handler: c3_rhs,
        ..
    } = &c3.kind
    else {
        panic!("expected Catch for c3");
    };
    assert_eq!(c3_bind.as_ref().map(|i| i.name.as_str()), Some("err"));
    assert!(matches!(
        c3_rhs.kind,
        ExprKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ));

    // 4. Lower than comparisons: `(a() == 1) catch false`
    let StmtKind::Let { value: c4, .. } = &stmts[3].kind else {
        panic!("expected let c4");
    };
    let ExprKind::Catch { expr: c4_lhs, .. } = &c4.kind else {
        panic!("expected Catch for c4");
    };
    assert!(matches!(
        c4_lhs.kind,
        ExprKind::Binary {
            op: BinaryOp::Eq,
            ..
        }
    ));

    // 5. Lower than logical OR: `(a() || b()) catch false`
    let StmtKind::Let { value: c5, .. } = &stmts[4].kind else {
        panic!("expected let c5");
    };
    let ExprKind::Catch { expr: c5_lhs, .. } = &c5.kind else {
        panic!("expected Catch for c5");
    };
    assert!(matches!(
        c5_lhs.kind,
        ExprKind::Binary {
            op: BinaryOp::Or,
            ..
        }
    ));

    // 6. Higher than assignment: `x = (a() catch 0)`
    let StmtKind::Expr { expr: assign, .. } = &stmts[6].kind else {
        panic!("expected assign stmt");
    };
    let ExprKind::Assign { value, .. } = &assign.kind else {
        panic!("expected Assign, got: {:?}", assign.kind);
    };
    assert!(matches!(value.kind, ExprKind::Catch { .. }));
}

#[test]
fn parse_s4_where_pred_rejects_bare_expr_and_accepts_explicit_keywords() {
    let bare = parse("fn bad(x: i64) -> i64 where x > 0 { return x; }");
    assert!(
        bare.has_errors(),
        "bare `where x > 0` must be rejected after S4 convergence"
    );
    assert!(
        bare.diagnostics.iter().any(|d| d.code == "E0119"),
        "expected E0119 for bare where expr, got: {:?}",
        bare.diagnostics
    );

    let explicit = parse(
        r#"
fn good[T](x: i64) -> i64
    where T: Copy + Eq,
          requires x > 0,
          static requires x < 100,
          ensures result >= 0,
          static ensures result <= 100,
          invariant x != 0
{
    return x;
}
"#,
    );
    assert!(
        !explicit.has_errors(),
        "explicit where predicates should parse cleanly, got: {:?}",
        explicit.diagnostics
    );
    let ItemKind::Fn(f) = &explicit.module.items[0].kind else {
        panic!("expected fn item");
    };
    assert_eq!(f.where_clause.len(), 6);
    assert!(matches!(
        f.where_clause[0],
        WherePredicate::TypeBound { .. }
    ));
    assert!(matches!(f.where_clause[1], WherePredicate::Requires { .. }));
    assert!(matches!(
        f.where_clause[2],
        WherePredicate::StaticRequires { .. }
    ));
    assert!(matches!(f.where_clause[3], WherePredicate::Ensures { .. }));
    assert!(matches!(
        f.where_clause[4],
        WherePredicate::StaticEnsures { .. }
    ));
    assert!(matches!(
        f.where_clause[5],
        WherePredicate::Invariant { .. }
    ));
}

#[test]
fn parse_s5_control_flow_return_yield_fail_low_precedence() {
    let src = r#"
fn cf_return(a: i64, b: i64) -> i64 ! i32 {
    return a + b;
}

fn cf_fail(a: i64, b: i64) -> i64 ! i64 {
    fail a + b;
}

subscript cf_yield(arr: [i64; 4], i: i64) -> i64 {
    yield arr[i + 1] + 2;
}

fn cf_catch_interaction() -> i64 {
    let v = a() catch return 0;
    return a() catch 0;
}
"#;
    let res = parse(src);
    assert!(
        !res.has_errors(),
        "control-flow expressions should parse cleanly, got: {:?}",
        res.diagnostics
    );

    // `return a + b` => Return(Some(Add(a, b)))
    let ItemKind::Fn(f_ret) = &res.module.items[0].kind else {
        panic!("expected fn cf_return");
    };
    let StmtKind::Expr { expr: ret_expr, .. } = &f_ret.body.as_ref().unwrap().stmts[0].kind else {
        panic!("expected return stmt");
    };
    let ExprKind::Return { value: Some(val) } = &ret_expr.kind else {
        panic!("expected Return(Some(..)), got: {:?}", ret_expr.kind);
    };
    assert!(matches!(
        val.kind,
        ExprKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ));

    // `fail a + b` => Fail(Add(a, b))
    let ItemKind::Fn(f_fail) = &res.module.items[1].kind else {
        panic!("expected fn cf_fail");
    };
    let StmtKind::Expr {
        expr: fail_expr, ..
    } = &f_fail.body.as_ref().unwrap().stmts[0].kind
    else {
        panic!("expected fail stmt");
    };
    let ExprKind::Fail { error } = &fail_expr.kind else {
        panic!("expected Fail(..), got: {:?}", fail_expr.kind);
    };
    assert!(matches!(
        error.kind,
        ExprKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ));

    // `yield arr[i + 1] + 2` => Yield(Add(Index(..), 2))
    let ItemKind::Subscript(sub) = &res.module.items[2].kind else {
        panic!("expected subscript cf_yield");
    };
    let StmtKind::Expr {
        expr: yield_expr, ..
    } = &sub.body.as_ref().unwrap().stmts[0].kind
    else {
        panic!("expected yield stmt");
    };
    let ExprKind::Yield { value: yval, .. } = &yield_expr.kind else {
        panic!("expected Yield(..), got: {:?}", yield_expr.kind);
    };
    assert!(matches!(
        yval.kind,
        ExprKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ));

    // `let v = a() catch return 0;` and `return a() catch 0;`
    let ItemKind::Fn(f_ci) = &res.module.items[3].kind else {
        panic!("expected fn cf_catch_interaction");
    };
    let ci_stmts = &f_ci.body.as_ref().unwrap().stmts;
    let StmtKind::Let { value: v_init, .. } = &ci_stmts[0].kind else {
        panic!("expected let v");
    };
    let ExprKind::Catch { handler, .. } = &v_init.kind else {
        panic!("expected Catch in let v");
    };
    assert!(matches!(handler.kind, ExprKind::Return { value: Some(_) }));

    let StmtKind::Expr {
        expr: ret_catch, ..
    } = &ci_stmts[1].kind
    else {
        panic!("expected return a() catch 0");
    };
    let ExprKind::Return {
        value: Some(rc_val),
    } = &ret_catch.kind
    else {
        panic!("expected Return(Some(Catch(..)))");
    };
    assert!(matches!(rc_val.kind, ExprKind::Catch { .. }));
}

#[test]
fn parse_p05_ll2_struct_literals_and_unified_attributes() {
    let src = r#"
@repr(C)
@align(64)
@packed
frozen struct Point {
    x: i64,
    y: i64,
}

@section(".text.boot")
@interrupt
fn boot_entry() -> i64 {
    if Point.{ x: 1, y: 2 }.x == 1 {
        let p: Point = .{ x: 3, y: 4 };
        return p.x + p.y;
    }
    return 0;
}

fn make_origin() -> Point {
    return .{ x: 0, y: 0 };
}
"#;
    let res = parse_named("p05_e3_e1bis.fmx", src);
    assert!(
        !res.has_errors(),
        "expected clean parse, got: {}",
        res.render_diagnostics_human()
    );
    assert_eq!(res.module.items.len(), 3);

    // Check attributes on Point: @repr(C), @align(64), @packed
    let pt_attrs = &res.module.items[0].attrs;
    assert_eq!(pt_attrs.len(), 3);
    assert_eq!(pt_attrs[0].name.name, "repr");
    assert_eq!(pt_attrs[0].args.len(), 1);
    assert_eq!(pt_attrs[1].name.name, "align");
    assert_eq!(pt_attrs[1].args.len(), 1);
    assert_eq!(pt_attrs[2].name.name, "packed");
    assert!(pt_attrs[2].args.is_empty());

    // Check attributes on boot_entry: @section(".text.boot"), @interrupt
    let fn_attrs = &res.module.items[1].attrs;
    assert_eq!(fn_attrs.len(), 2);
    assert_eq!(fn_attrs[0].name.name, "section");
    assert_eq!(fn_attrs[0].args.len(), 1);
    assert_eq!(fn_attrs[1].name.name, "interrupt");
    assert!(fn_attrs[1].args.is_empty());

    // Check `if Point.{ x: 1, y: 2 }.x == 1 { ... }` parsed without ambiguity
    let ItemKind::Fn(boot_fn) = &res.module.items[1].kind else {
        panic!("expected fn boot_entry");
    };
    let StmtKind::Expr { expr: if_expr, .. } = &boot_fn.body.as_ref().unwrap().stmts[0].kind else {
        panic!("expected if expr");
    };
    let ExprKind::If {
        cond, then_branch, ..
    } = &if_expr.kind
    else {
        panic!("expected If");
    };
    let ExprKind::Binary { lhs, .. } = &cond.kind else {
        panic!("expected Binary cond");
    };
    let ExprKind::Field { receiver, field } = &lhs.kind else {
        panic!("expected Field on StructLit");
    };
    assert_eq!(field.name, "x");
    assert!(matches!(
        receiver.kind,
        ExprKind::StructLit { ref path, .. } if path.len() == 1 && path[0].name == "Point"
    ));

    // Check anonymous `.{ x: 3, y: 4 }` in `let p: Point = .{ ... };`
    let StmtKind::Let {
        value: anon_let, ..
    } = &then_branch.stmts[0].kind
    else {
        panic!("expected let p");
    };
    assert!(matches!(
        anon_let.kind,
        ExprKind::StructLit { ref path, ref fields, .. } if path.is_empty() && fields.len() == 2
    ));

    // Check anonymous `return .{ x: 0, y: 0 };`
    let ItemKind::Fn(orig_fn) = &res.module.items[2].kind else {
        panic!("expected fn make_origin");
    };
    let StmtKind::Expr { expr: ret_expr, .. } = &orig_fn.body.as_ref().unwrap().stmts[0].kind
    else {
        panic!("expected return stmt");
    };
    let ExprKind::Return {
        value: Some(ret_val),
    } = &ret_expr.kind
    else {
        panic!("expected Return(Some(..))");
    };
    assert!(matches!(
        ret_val.kind,
        ExprKind::StructLit { ref path, ref fields, .. } if path.is_empty() && fields.len() == 2
    ));
}
