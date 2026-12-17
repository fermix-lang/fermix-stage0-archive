use fermix_comptime::{
    ComptimeConfig, ComptimeEngine, ComptimeError, ComptimeValue, expand_arena_struct,
    expand_soa_struct, expand_soa_struct_named, reflect_module_structs, render_struct_decl,
    render_type_expr,
};
use fermix_syntax::ast::{ExprKind, ItemKind, LayoutModifier, Literal, TypeKind};
use fermix_syntax::parse;

fn parse_clean(src: &str) -> fermix_syntax::ast::ModuleFile {
    let res = parse(src);
    assert!(
        res.diagnostics.is_empty(),
        "expected clean parse, got diagnostics: {:?}\nsource:\n{}",
        res.diagnostics,
        src
    );
    res.module
}

fn first_const_expr(src: &str) -> fermix_syntax::ast::Expr {
    let module = parse_clean(src);
    for item in module.items {
        if let ItemKind::Const(c) = item.kind {
            return c.value;
        }
    }
    panic!("no const item found in source");
}

#[test]
fn particle_soa_1024_expansion_from_real_fermix_source() {
    let src = r#"
module sim.particles;

frozen struct Particle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
}

comptime const COUNT: usize = 1024;
comptime const FIELD_COUNT: usize = Particle.fields.len;
"#;

    let module = parse_clean(src);

    // 1. Direct module reflection check.
    let reflected = reflect_module_structs(&module);
    let particle_meta = reflected.get("Particle").expect("Particle reflected");
    assert_eq!(particle_meta.layout, LayoutModifier::Frozen);
    let field_names: Vec<&str> = particle_meta
        .fields
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(field_names, vec!["x", "y", "vx", "vy"]);

    // 2. Register module into ComptimeEngine and check evaluated comptime constants.
    let mut engine = ComptimeEngine::default();
    engine
        .register_module(&module)
        .expect("module registration");
    assert_eq!(engine.get_const("COUNT"), Some(&ComptimeValue::Int(1024)));
    assert_eq!(
        engine.get_const("FIELD_COUNT"),
        Some(&ComptimeValue::Int(4))
    );

    // 3. Expand SoA(Particle, 1024) via engine API.
    let soa = engine
        .expand_soa("Particle", 1024)
        .expect("SoA(Particle, 1024) expansion");
    assert_eq!(soa.layout, LayoutModifier::Frozen);
    assert_eq!(soa.name.name, "ParticleSoA_1024");
    assert_eq!(soa.fields.len(), 4);

    let expected_names = ["x", "y", "vx", "vy"];
    for (field, expected_name) in soa.fields.iter().zip(expected_names) {
        assert_eq!(field.name.name, expected_name);
        assert!(field.is_pub);
        match &field.ty.kind {
            TypeKind::Array { elem, len } => {
                assert_eq!(render_type_expr(elem), "f32");
                assert_eq!(
                    len.kind,
                    ExprKind::Literal(Literal::Int("1024".to_string()))
                );
            }
            other => panic!("expected fixed-length array type, found {other:?}"),
        }
    }

    // 4. Evaluate `SoA(Particle, COUNT)` directly as a Fermix comptime expression.
    let expr = first_const_expr("comptime const LAYOUT: Type = SoA(Particle, COUNT);");
    let eval_val = engine.eval_expr(&expr).expect("eval SoA(Particle, COUNT)");
    assert_eq!(
        eval_val,
        ComptimeValue::GeneratedStruct(Box::new(soa.clone()))
    );

    // 5. Render generated SoA struct to Fermix source and verify clean round-trip parse.
    let rendered = render_struct_decl(&soa);
    let reparsed = parse_clean(&rendered);
    assert_eq!(reparsed.items.len(), 1);
    match &reparsed.items[0].kind {
        ItemKind::Struct(s) => {
            assert_eq!(s.layout, LayoutModifier::Frozen);
            assert_eq!(s.name.name, "ParticleSoA_1024");
            assert_eq!(s.fields.len(), 4);
            assert_eq!(render_type_expr(&s.fields[0].ty), "[f32; 1024]");
            assert_eq!(render_type_expr(&s.fields[3].ty), "[f32; 1024]");
        }
        other => panic!("expected struct item after reparse, found {other:?}"),
    }

    // 6. Custom-named SoA expansion helper.
    let raw_particle = engine.get_struct("Particle").unwrap();
    let custom_soa =
        expand_soa_struct_named(raw_particle, "ParticleBatch", 1024).expect("custom named SoA");
    assert_eq!(custom_soa.name.name, "ParticleBatch");
}

#[test]
fn soa_rejects_non_frozen_empty_and_zero_capacity_structs() {
    let src = r#"
struct NonFrozen {
    x: f32,
}
resilient struct ResilientType {
    x: f32,
}
frozen struct EmptyFrozen {}
frozen struct ValidFrozen {
    a: u64,
}
"#;
    let module = parse_clean(src);
    let mut engine = ComptimeEngine::default();
    engine.register_module(&module).unwrap();

    let err_default = engine.expand_soa("NonFrozen", 64).unwrap_err();
    assert!(matches!(
        err_default,
        ComptimeError::NonFrozenStructForSoa { .. }
    ));
    assert_eq!(err_default.code(), "E0412");

    let err_resilient = engine.expand_soa("ResilientType", 64).unwrap_err();
    assert!(matches!(
        err_resilient,
        ComptimeError::NonFrozenStructForSoa { .. }
    ));

    let err_empty = engine.expand_soa("EmptyFrozen", 64).unwrap_err();
    assert!(matches!(err_empty, ComptimeError::EmptyStructForSoa { .. }));
    assert_eq!(err_empty.code(), "E0413");

    let valid = engine.get_struct("ValidFrozen").unwrap();
    let err_zero = expand_soa_struct(valid, 0).unwrap_err();
    assert!(matches!(
        err_zero,
        ComptimeError::InvalidCapacity { cap: 0, .. }
    ));
    assert_eq!(err_zero.code(), "E0414");
}

#[test]
fn reflection_comptime_for_over_struct_fields() {
    let src = r#"
frozen struct Particle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
}

comptime fn count_pub_fields() -> usize {
    var total: usize = 0;
    comptime for f in Particle.fields {
        if f.is_pub {
            total += 1;
        }
    }
    return total;
}

comptime const PUB_FIELDS: usize = count_pub_fields();
comptime const FIRST_FIELD_NAME: str = Particle.fields[0].name;
comptime const VIA_INTRINSIC: usize = @fields(Particle).len;
"#;
    let module = parse_clean(src);
    let mut engine = ComptimeEngine::default();
    engine.register_module(&module).expect("eval reflection");

    assert_eq!(engine.get_const("PUB_FIELDS"), Some(&ComptimeValue::Int(4)));
    assert_eq!(
        engine.get_const("FIRST_FIELD_NAME"),
        Some(&ComptimeValue::Str("x".to_string()))
    );
    assert_eq!(
        engine.get_const("VIA_INTRINSIC"),
        Some(&ComptimeValue::Int(4))
    );
}

#[test]
fn constant_folding_arithmetic_comparisons_booleans_and_comptime_if() {
    let src = r#"
comptime const LANES: i64 = 16;
comptime const ALIGN: i64 = (LANES * 4) + (0x10 - 16);
comptime const IS_SIMD_WIDE: bool = (ALIGN >= 64) && !(LANES < 8);
comptime const SHORT_CIRCUIT: bool = false && (1 / 0 == 0);
comptime const BRANCHED: i64 = comptime if IS_SIMD_WIDE {
    ALIGN * 2
} else {
    1 / 0
};

fn compute_stride() -> i64 {
    let folded: i64 = comptime if LANES == 16 {
        (4 + 4) * 8
    } else {
        @compile_error("unreachable dead branch")
    };
    return folded;
}
"#;
    let module = parse_clean(src);
    let mut engine = ComptimeEngine::default();
    let folded_module = engine.fold_module(&module).expect("fold module");

    assert_eq!(engine.get_const("ALIGN"), Some(&ComptimeValue::Int(64)));
    assert_eq!(
        engine.get_const("IS_SIMD_WIDE"),
        Some(&ComptimeValue::Bool(true))
    );
    assert_eq!(
        engine.get_const("SHORT_CIRCUIT"),
        Some(&ComptimeValue::Bool(false))
    );
    assert_eq!(engine.get_const("BRANCHED"), Some(&ComptimeValue::Int(128)));

    // Verify AST folding inside `compute_stride`: `comptime if` collapsed to literal `64`.
    let compute_fn = folded_module
        .items
        .iter()
        .find_map(|item| match &item.kind {
            ItemKind::Fn(f) if f.name.name == "compute_stride" => Some(f),
            _ => None,
        })
        .expect("compute_stride fn");
    let body = compute_fn.body.as_ref().unwrap();
    match &body.stmts[0].kind {
        fermix_syntax::ast::StmtKind::Let { value, .. } => {
            assert_eq!(
                value.kind,
                ExprKind::Literal(Literal::Int("64".to_string()))
            );
        }
        other => panic!("expected folded let stmt, got {other:?}"),
    }
}

#[test]
fn fuel_limit_intercepts_infinite_loops_and_recursion_deterministically() {
    // 1. Infinite `while true` loop.
    let while_src = r#"
comptime const BAD: i64 = comptime {
    var x: i64 = 0;
    while true {
        x += 1;
    }
    x
};
"#;
    let while_expr = first_const_expr(while_src);
    let mut engine1 = ComptimeEngine::with_fuel_limit(128);
    let err1 = engine1.eval_expr(&while_expr).unwrap_err();
    assert!(matches!(
        err1,
        ComptimeError::FuelExhausted {
            limit: 128,
            steps_used: 128,
            ..
        }
    ));
    assert_eq!(err1.code(), "E0401");
    let diag = err1.to_diagnostic();
    assert_eq!(diag.code, "E0401");
    assert!(diag.help.is_some());

    // Determinism check: identical run produces identical error and step count.
    let mut engine2 = ComptimeEngine::with_fuel_limit(128);
    let err2 = engine2.eval_expr(&while_expr).unwrap_err();
    assert_eq!(err1, err2);
    assert_eq!(engine1.steps_used(), engine2.steps_used());

    // 2. Infinite `loop {}`.
    let loop_expr = first_const_expr("comptime const SPIN: i64 = comptime { loop {} };");
    let mut engine_loop = ComptimeEngine::with_fuel_limit(32);
    let err_loop = engine_loop.eval_expr(&loop_expr).unwrap_err();
    assert!(matches!(
        err_loop,
        ComptimeError::FuelExhausted { limit: 32, .. }
    ));

    // 3. Unbounded recursion hits recursion depth limit before stack overflow.
    let rec_src = r#"
comptime fn recurse(n: i64) -> i64 {
    return recurse(n + 1);
}
comptime const BOOM: i64 = recurse(0);
"#;
    let rec_module = parse_clean(rec_src);
    let mut engine_rec = ComptimeEngine::new(ComptimeConfig {
        fuel_limit: 50_000,
        max_recursion_depth: 16,
    });
    let err_rec = engine_rec.register_module(&rec_module).unwrap_err();
    assert!(matches!(
        err_rec,
        ComptimeError::RecursionLimitExceeded { limit: 16, .. }
    ));
    assert_eq!(err_rec.code(), "E0402");
}

#[test]
fn arena_struct_expansion_has_generational_handle_and_compact_method() {
    let arena = expand_arena_struct("Particle", 4096).expect("expand Particle Arena");

    // 1. Generational handle: frozen struct ParticleHandle { pub index: u32, pub gen: u32 }
    assert_eq!(arena.handle_struct.layout, LayoutModifier::Frozen);
    assert_eq!(arena.handle_struct.name.name, "ParticleHandle");
    let handle_fields: Vec<(&str, String)> = arena
        .handle_struct
        .fields
        .iter()
        .map(|f| (f.name.name.as_str(), render_type_expr(&f.ty)))
        .collect();
    assert_eq!(
        handle_fields,
        vec![("index", "u32".to_string()), ("gen", "u32".to_string())]
    );

    // 2. Arena storage struct: dense slots + generation counters + sparse/dense maps + tombstone counter.
    assert_eq!(arena.arena_struct.layout, LayoutModifier::Frozen);
    assert_eq!(arena.arena_struct.name.name, "ParticleArena_4096");
    let arena_fields: Vec<(&str, String)> = arena
        .arena_struct
        .fields
        .iter()
        .map(|f| (f.name.name.as_str(), render_type_expr(&f.ty)))
        .collect();
    assert_eq!(
        arena_fields,
        vec![
            ("slots", "[Particle; 4096]".to_string()),
            ("generations", "[u32; 4096]".to_string()),
            ("alive", "[bool; 4096]".to_string()),
            ("sparse_to_dense", "[u32; 4096]".to_string()),
            ("dense_to_sparse", "[u32; 4096]".to_string()),
            ("len", "u32".to_string()),
            ("tombstones", "u32".to_string()),
            ("capacity", "u32".to_string()),
        ]
    );

    // 3. Impl block methods include `compact(inout self) -> u32`.
    let method_names: Vec<&str> = arena
        .impl_block
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Fn(f) => Some(f.name.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        method_names,
        vec![
            "is_valid",
            "live_count",
            "tombstone_count",
            "remove",
            "compact"
        ]
    );

    // 4. Render full Arena expansion to Fermix source and verify clean parse by `fermix-syntax`.
    let rendered = arena.render_fermix();
    let reparsed = parse_clean(&rendered);
    assert_eq!(reparsed.items.len(), 3);
    assert!(matches!(reparsed.items[0].kind, ItemKind::Struct(_)));
    assert!(matches!(reparsed.items[1].kind, ItemKind::Struct(_)));
    assert!(matches!(reparsed.items[2].kind, ItemKind::Impl(_)));

    // 5. Validation errors for bad inputs.
    assert!(matches!(
        expand_arena_struct("Particle", 0),
        Err(ComptimeError::InvalidCapacity { .. })
    ));
    assert!(matches!(
        expand_arena_struct("123BadName", 16),
        Err(ComptimeError::InvalidIdentifier { .. })
    ));
}

#[test]
fn monomorphize_generic_functions_and_structs() {
    use fermix_comptime::{monomorphize_module, render_type_expr};
    use fermix_syntax::ast::StmtKind;

    let src = r#"
module demo.generics;

frozen struct Pair[T, U] {
    pub first: T,
    pub second: U,
}

fn max[T](a: T, b: T) -> T {
    if a > b {
        return a;
    }
    return b;
}

fn use_generics() -> i64 {
    let p: Pair[i64, f64] = Pair.[i64, f64].{ first: 10, second: 3.5 };
    let nested: Pair[Pair[i64, f64], bool] = Pair.[Pair[i64, f64], bool].{
        first: p,
        second: true,
    };
    let a: i64 = max.[i64](10, 42);
    let b: i64 = max.[i64](1, 2);
    let c: f64 = max.[f64](1.5, 2.5);
    return a + b;
}
"#;

    let module = parse_clean(src);
    let mono = monomorphize_module(&module).expect("monomorphize_module");

    // Generic templates must be stripped from output.
    for item in &mono.items {
        match &item.kind {
            ItemKind::Fn(f) => assert!(
                f.generics.is_empty(),
                "unexpected remaining generic fn `{}`",
                f.name.name
            ),
            ItemKind::Struct(s) => assert!(
                s.generics.is_empty(),
                "unexpected remaining generic struct `{}`",
                s.name.name
            ),
            _ => {}
        }
    }

    // Check specialized structs: Pair__i64_f64 and Pair__Pair__i64_f64_bool.
    let pair_i64_f64 = mono
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Struct(s) if s.name.name == "Pair__i64_f64" => Some(s),
            _ => None,
        })
        .expect("Pair__i64_f64 specialized");
    assert_eq!(render_type_expr(&pair_i64_f64.fields[0].ty), "i64");
    assert_eq!(render_type_expr(&pair_i64_f64.fields[1].ty), "f64");

    let pair_nested = mono
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Struct(s) if s.name.name == "Pair__Pair__i64_f64_bool" => Some(s),
            _ => None,
        })
        .expect("Pair__Pair__i64_f64_bool specialized");
    assert_eq!(render_type_expr(&pair_nested.fields[0].ty), "Pair__i64_f64");
    assert_eq!(render_type_expr(&pair_nested.fields[1].ty), "bool");

    // Check specialized functions: max__i64 (deduplicated!) and max__f64.
    let max_i64_count = mono
        .items
        .iter()
        .filter(|it| matches!(&it.kind, ItemKind::Fn(f) if f.name.name == "max__i64"))
        .count();
    assert_eq!(max_i64_count, 1, "max__i64 should be emitted exactly once");

    let max_f64 = mono
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Fn(f) if f.name.name == "max__f64" => Some(f),
            _ => None,
        })
        .expect("max__f64 specialized");
    assert_eq!(render_type_expr(&max_f64.params[0].ty), "f64");
    assert_eq!(render_type_expr(max_f64.ret_type.as_ref().unwrap()), "f64");

    // Verify call sites in `use_generics` were rewritten to mangled names.
    let caller = mono
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Fn(f) if f.name.name == "use_generics" => Some(f),
            _ => None,
        })
        .expect("use_generics preserved");
    let body = caller.body.as_ref().unwrap();
    match &body.stmts[0].kind {
        StmtKind::Let { ty: Some(t), .. } => {
            assert_eq!(render_type_expr(t), "Pair__i64_f64");
        }
        other => panic!("expected rewritten Pair__i64_f64 let, got {other:?}"),
    }
    match &body.stmts[2].kind {
        StmtKind::Let { value, .. } => match &value.kind {
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Path {
                    segments,
                    type_args,
                } => {
                    assert_eq!(segments.last().unwrap().name, "max__i64");
                    assert!(type_args.is_empty());
                }
                other => panic!("expected path callee, got {other:?}"),
            },
            other => panic!("expected call expr, got {other:?}"),
        },
        other => panic!("expected let stmt, got {other:?}"),
    }
}

#[test]
fn monomorphize_handles_self_recursion_and_blocks_polymorphic_blowup() {
    use fermix_comptime::{monomorphize_module, monomorphize_module_with_fuel};

    // 1. Self-recursive generic function terminates cleanly in 1 instantiation.
    let self_rec_src = r#"
fn id_rec[T](x: T, n: i64) -> T {
    if n <= 0 {
        return x;
    }
    return id_rec.[T](x, n - 1);
}

fn entry() -> i64 {
    return id_rec.[i64](7, 3);
}
"#;
    let self_rec_mod = parse_clean(self_rec_src);
    let mono_ok = monomorphize_module(&self_rec_mod).expect("self-recursion terminates");
    assert!(
        mono_ok
            .items
            .iter()
            .any(|it| matches!(&it.kind, ItemKind::Fn(f) if f.name.name == "id_rec__i64"))
    );

    // 2. Infinite polymorphic recursion hits fuel limit deterministically.
    let blowup_src = r#"
struct Wrap[T] {
    inner: T,
}

fn diverge[T](x: T) -> i64 {
    let w: Wrap[T] = Wrap.[T].{ inner: x };
    return diverge.[Wrap[T]](w);
}

fn entry() -> i64 {
    return diverge.[i64](0);
}
"#;
    let blowup_mod = parse_clean(blowup_src);
    let err = monomorphize_module_with_fuel(&blowup_mod, 12).unwrap_err();
    assert!(matches!(
        err,
        ComptimeError::FuelExhausted { limit: 12, .. }
    ));
    assert_eq!(err.code(), "E0401");

    // 3. Arity mismatch on generic arguments returns E0409.
    let bad_arity_src = r#"
struct Pair[T, U] {
    a: T,
    b: U,
}
fn bad(p: Pair[i64]) -> i64 {
    return 0;
}
"#;
    let bad_mod = parse_clean(bad_arity_src);
    let err_arity = monomorphize_module(&bad_mod).unwrap_err();
    assert!(matches!(
        err_arity,
        ComptimeError::ArityMismatch {
            expected: 2,
            found: 1,
            ..
        }
    ));
    assert_eq!(err_arity.code(), "E0409");
}
