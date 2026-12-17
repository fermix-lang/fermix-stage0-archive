//! Standalone Lean 4 proof-obligation & data-model emitter (`fmx-lean-v1`).
//!
//! Projects Fermix `AbiModule` enums/structs and `where` contracts (`requires`,
//! `static requires`, `ensures`, `static ensures`, plus bounded-integer return
//! no-overflow invariants) into a zero-external-dependency `.lean` file compatible
//! with `fermix-lang/fermix-formal/scripts/verify_emitted_lean.py`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use fermix_abi::{AbiModule, AbiType, AbiTypeKind, PrimitiveType};
use fermix_syntax::SourceFile;
use fermix_syntax::ast as a;

/// Returns `(min, max)` inclusive integer bounds for a Fermix integer type name.
fn int_type_bounds(ty_name: &str) -> Option<(i128, i128)> {
    match ty_name {
        "u8" => Some((0, 255)),
        "u16" => Some((0, 65_535)),
        "u32" => Some((0, 4_294_967_295)),
        "i8" => Some((-128, 127)),
        "i16" => Some((-32_768, 32_767)),
        "i32" => Some((-2_147_483_648, 2_147_483_647)),
        "i64" => Some((i64::MIN as i128, i64::MAX as i128)),
        "isize" => Some((i64::MIN as i128, i64::MAX as i128)),
        "u64" | "usize" => Some((0, i64::MAX as i128)),
        _ => None,
    }
}

fn type_expr_name(ty: &a::TypeExpr) -> Option<&str> {
    match &ty.kind {
        a::TypeKind::Path(tp) if tp.segments.len() == 1 => Some(tp.segments[0].name.as_str()),
        _ => None,
    }
}

fn abi_type_to_lean(ty: &AbiType, unit_enums: &HashSet<String>) -> Option<String> {
    match ty.kind() {
        AbiTypeKind::Prim => match ty {
            AbiType::Primitive(PrimitiveType::Bool) => Some("Bool".to_string()),
            AbiType::Primitive(
                PrimitiveType::I8
                | PrimitiveType::U8
                | PrimitiveType::I16
                | PrimitiveType::U16
                | PrimitiveType::I32
                | PrimitiveType::U32
                | PrimitiveType::I64
                | PrimitiveType::U64
                | PrimitiveType::Isize
                | PrimitiveType::Usize,
            ) => Some("Int".to_string()),
            _ => None,
        },
        AbiTypeKind::Enum => match ty {
            AbiType::Enum(layout) if unit_enums.contains(&layout.name) => Some(layout.name.clone()),
            _ => None,
        },
        AbiTypeKind::FixedArray
        | AbiTypeKind::Slice
        | AbiTypeKind::Inout
        | AbiTypeKind::Struct
        | AbiTypeKind::Ptr => None,
    }
}

fn parse_int_literal(raw: &str) -> Option<i128> {
    let cleaned = raw.replace('_', "");
    let trimmed = cleaned.trim_end_matches([
        'u', 'i', '8', '1', '6', '3', '2', '4', 's', 'z', 'e', // fallback handled below
    ]);
    let _ = trimmed;
    let body = [
        "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize",
    ]
    .iter()
    .find_map(|sfx| cleaned.strip_suffix(sfx))
    .unwrap_or(cleaned.as_str());

    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        i128::from_str_radix(oct, 8).ok()
    } else {
        body.parse::<i128>().ok()
    }
}

fn sanitize_lean_ident(name: &str) -> String {
    match name {
        "in" | "end" | "def" | "theorem" | "where" | "match" | "if" | "then" | "else" | "let"
        | "fun" | "by" | "do" | "return" | "type" | "Prop" | "Type" | "Sort" => {
            format!("fmx_{name}")
        }
        other => other.to_string(),
    }
}

struct LeanExprCtx<'a> {
    int_params: &'a HashSet<String>,
    bool_params: &'a HashSet<String>,
    slice_params: &'a HashSet<String>,
    result_subst: Option<&'a str>,
}

fn expr_to_lean_int(expr: &a::Expr, ctx: &LeanExprCtx<'_>) -> Option<String> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(raw)) => {
            let n = parse_int_literal(raw)?;
            if n < 0 {
                Some(format!("({n} : Int)"))
            } else {
                Some(format!("{n}"))
            }
        }
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
            let name = segments[0].name.as_str();
            if name == "result"
                && let Some(subst) = ctx.result_subst
            {
                return Some(format!("({subst})"));
            }
            if ctx.int_params.contains(name) {
                Some(format!("{}.toInt", sanitize_lean_ident(name)))
            } else {
                None
            }
        }
        a::ExprKind::Field { receiver, field } if field.name == "len" => {
            if let a::ExprKind::Path { segments, .. } = &receiver.kind
                && segments.len() == 1
                && ctx.slice_params.contains(segments[0].name.as_str())
            {
                let base = sanitize_lean_ident(&segments[0].name);
                return Some(format!("{base}_len.toInt"));
            }
            None
        }
        a::ExprKind::Cast { expr: inner, .. } => expr_to_lean_int(inner, ctx),
        a::ExprKind::Unary {
            op: a::UnaryOp::Neg,
            expr: inner,
        } => {
            let sub = expr_to_lean_int(inner, ctx)?;
            Some(format!("(-({sub}))"))
        }
        a::ExprKind::Binary { op, lhs, rhs } => {
            let l = expr_to_lean_int(lhs, ctx)?;
            let r = expr_to_lean_int(rhs, ctx)?;
            match op {
                a::BinaryOp::Add => Some(format!("({l} + {r})")),
                a::BinaryOp::Sub => Some(format!("({l} - {r})")),
                a::BinaryOp::Mul => Some(format!("({l} * {r})")),
                _ => None,
            }
        }
        a::ExprKind::BuiltinCall {
            name,
            type_args,
            args,
        } => {
            let tname = type_args.first().and_then(|ta| match ta {
                a::TypeArg::Type(t) => match &t.kind {
                    a::TypeKind::Path(tp) if tp.segments.len() == 1 => {
                        Some(tp.segments[0].name.as_str())
                    }
                    _ => None,
                },
                _ => None,
            })?;
            let (lo, hi) = int_type_bounds(tname)?;
            match name.name.as_str() {
                "sat_clamp" if args.len() == 3 => {
                    let x = expr_to_lean_int(&args[0].expr, ctx)?;
                    let l = expr_to_lean_int(&args[1].expr, ctx)?;
                    let h = expr_to_lean_int(&args[2].expr, ctx)?;
                    Some(format!(
                        "(if {l} > {h} then {l} else if {x} < {l} then {l} else if {x} > {h} then {h} else {x})"
                    ))
                }
                "sat_add" | "sat_sub" | "sat_mul" if args.len() == 2 => {
                    let a = expr_to_lean_int(&args[0].expr, ctx)?;
                    let b = expr_to_lean_int(&args[1].expr, ctx)?;
                    let op_sym = match name.name.as_str() {
                        "sat_add" => "+",
                        "sat_sub" => "-",
                        _ => "*",
                    };
                    let expr_s = format!("({a} {op_sym} {b})");
                    Some(format!(
                        "(if {expr_s} > ({hi} : Int) then ({hi} : Int) else if {expr_s} < ({lo} : Int) then ({lo} : Int) else {expr_s})"
                    ))
                }
                "wrap_add" | "wrap_sub" | "wrap_mul" if args.len() == 2 => {
                    let a = expr_to_lean_int(&args[0].expr, ctx)?;
                    let b = expr_to_lean_int(&args[1].expr, ctx)?;
                    let op_sym = match name.name.as_str() {
                        "wrap_add" => "+",
                        "wrap_sub" => "-",
                        _ => "*",
                    };
                    let modulus: i128 = hi - lo + 1;
                    let expr_s = format!("({a} {op_sym} {b})");
                    if lo == 0 {
                        Some(format!("({expr_s} % ({modulus} : Int))"))
                    } else {
                        Some(format!(
                            "((({expr_s} - ({lo} : Int)) % ({modulus} : Int)) + ({lo} : Int))"
                        ))
                    }
                }
                "bf_get" if args.len() == 3 => {
                    let raw = expr_to_lean_int(&args[0].expr, ctx)?;
                    let off = match &args[1].expr.kind {
                        a::ExprKind::Literal(a::Literal::Int(s)) => parse_int_literal(s)?,
                        _ => return None,
                    };
                    let width = match &args[2].expr.kind {
                        a::ExprKind::Literal(a::Literal::Int(s)) => parse_int_literal(s)?,
                        _ => return None,
                    };
                    if !(0..64).contains(&off) || !(1..=64).contains(&width) {
                        return None;
                    }
                    let mod_pow: i128 = 1i128 << (width as u32);
                    if off == 0 {
                        Some(format!("(({raw}) % ({mod_pow} : Int))"))
                    } else {
                        let div_pow: i128 = 1i128 << (off as u32);
                        Some(format!(
                            "((({raw}) / ({div_pow} : Int)) % ({mod_pow} : Int))"
                        ))
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn expr_to_lean_prop(expr: &a::Expr, ctx: &LeanExprCtx<'_>) -> Option<String> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Bool(true)) => Some("True".to_string()),
        a::ExprKind::Literal(a::Literal::Bool(false)) => Some("False".to_string()),
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
            let name = segments[0].name.as_str();
            if ctx.bool_params.contains(name) {
                Some(format!("({} = true)", sanitize_lean_ident(name)))
            } else {
                None
            }
        }
        a::ExprKind::Unary {
            op: a::UnaryOp::Not,
            expr: inner,
        } => {
            let sub = expr_to_lean_prop(inner, ctx)?;
            Some(format!("(¬ {sub})"))
        }
        a::ExprKind::Binary { op, lhs, rhs } => match op {
            a::BinaryOp::And => {
                let l = expr_to_lean_prop(lhs, ctx)?;
                let r = expr_to_lean_prop(rhs, ctx)?;
                Some(format!("({l} ∧ {r})"))
            }
            a::BinaryOp::Or => {
                let l = expr_to_lean_prop(lhs, ctx)?;
                let r = expr_to_lean_prop(rhs, ctx)?;
                Some(format!("({l} ∨ {r})"))
            }
            a::BinaryOp::Eq
            | a::BinaryOp::Ne
            | a::BinaryOp::Lt
            | a::BinaryOp::Le
            | a::BinaryOp::Gt
            | a::BinaryOp::Ge => {
                let l = expr_to_lean_int(lhs, ctx)?;
                let r = expr_to_lean_int(rhs, ctx)?;
                let sym = match op {
                    a::BinaryOp::Eq => "=",
                    a::BinaryOp::Ne => "≠",
                    a::BinaryOp::Lt => "<",
                    a::BinaryOp::Le => "≤",
                    a::BinaryOp::Gt => ">",
                    a::BinaryOp::Ge => "≥",
                    _ => unreachable!(),
                };
                Some(format!("({l} {sym} {r})"))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Extracts a pure single-return expression from a simple function body, if present.
fn extract_single_return_expr(body: &a::Block) -> Option<&a::Expr> {
    if body.stmts.is_empty() {
        return body.tail.as_deref();
    }
    if body.stmts.len() == 1
        && body.tail.is_none()
        && let a::StmtKind::Expr { expr, .. } = &body.stmts[0].kind
        && let a::ExprKind::Return { value: Some(ret) } = &expr.kind
    {
        return Some(ret.as_ref());
    }
    None
}

/// Emits a standalone, zero-dependency Lean 4 verification file conforming to
/// `fermix-formal` schema `fmx-lean-v1`.
pub fn emit_lean_module(
    source: &SourceFile,
    module_ast: &a::ModuleFile,
    abi_mod: &AbiModule,
) -> String {
    let mut out = String::new();
    writeln!(out, "-- fermix1 emit-lean schema: fmx-lean-v1").unwrap();
    writeln!(out, "-- module: {}", abi_mod.module_name).unwrap();
    writeln!(out, "-- source: {}", source.name()).unwrap();
    writeln!(
        out,
        "-- Zero external dependencies (Lean 4 standard library only)."
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "namespace FermixObligation").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "abbrev I64 := BitVec 64").unwrap();
    writeln!(out).unwrap();

    // 1. Project unit enums from canonical AbiModule SSOT.
    let mut unit_enums: HashSet<String> = HashSet::new();
    for edef in &abi_mod.enums {
        let is_unit = edef.variants.iter().all(|v| v.fields.is_empty());
        if !is_unit || edef.variants.is_empty() {
            continue;
        }
        unit_enums.insert(edef.name.clone());
        writeln!(out, "inductive {} where", edef.name).unwrap();
        for v in &edef.variants {
            writeln!(out, "  | {}", v.name).unwrap();
        }
        writeln!(out, "  deriving DecidableEq, Repr").unwrap();
        writeln!(out).unwrap();
    }

    // 2. Project scalar/enum structs from canonical AbiModule SSOT.
    for sdef in &abi_mod.structs {
        let mut fields_lean: Vec<(String, String)> = Vec::new();
        let mut all_supported = !sdef.fields.is_empty();
        for f in &sdef.fields {
            if let Some(lty) = abi_type_to_lean(&f.ty, &unit_enums) {
                fields_lean.push((sanitize_lean_ident(&f.name), lty));
            } else {
                all_supported = false;
                break;
            }
        }
        if !all_supported {
            continue;
        }
        writeln!(out, "structure {} where", sdef.name).unwrap();
        for (fname, fty) in &fields_lean {
            writeln!(out, "  {fname} : {fty}").unwrap();
        }
        writeln!(out, "  deriving DecidableEq, Repr").unwrap();
        writeln!(out).unwrap();
    }

    // 3. Export proof obligations from `where` clauses and bounded integer returns.
    let mut ob_id: usize = 0;
    let mut emitted_names: Vec<String> = Vec::new();

    for item in &module_ast.items {
        let a::ItemKind::Fn(f) = &item.kind else {
            continue;
        };
        let Some(body) = &f.body else {
            continue;
        };
        let lc = source.line_col(f.span.start);

        if !f.where_clause.is_empty() {
            let mut int_params: HashSet<String> = HashSet::new();
            let mut bool_params: HashSet<String> = HashSet::new();
            let mut slice_params: HashSet<String> = HashSet::new();
            let mut binders: Vec<String> = Vec::new();
            let mut hyps: Vec<(String, String)> = Vec::new();
            let mut param_bounds: HashMap<String, (i128, i128)> = HashMap::new();

            for p in &f.params {
                let pname = sanitize_lean_ident(&p.name.name);
                match &p.ty.kind {
                    a::TypeKind::Slice { .. } => {
                        slice_params.insert(p.name.name.clone());
                        let len_ident = format!("{pname}_len");
                        binders.push(format!("({len_ident} : I64)"));
                        hyps.push((
                            format!("_h_{len_ident}_lo"),
                            format!("(0 : Int) ≤ {len_ident}.toInt"),
                        ));
                    }
                    a::TypeKind::Path(tp) if tp.segments.len() == 1 => {
                        let tname = tp.segments[0].name.as_str();
                        if tname == "bool" {
                            bool_params.insert(p.name.name.clone());
                            binders.push(format!("({pname} : Bool)"));
                        } else if let Some((lo, hi)) = int_type_bounds(tname) {
                            int_params.insert(p.name.name.clone());
                            param_bounds.insert(p.name.name.clone(), (lo, hi));
                            binders.push(format!("({pname} : I64)"));
                            hyps.push((
                                format!("_h_{pname}_lo"),
                                format!("({lo} : Int) ≤ {pname}.toInt"),
                            ));
                            hyps.push((format!("_h_{pname}_hi"), format!("{pname}.toInt ≤ {hi}")));
                        }
                    }
                    _ => {}
                }
            }

            let base_ctx = LeanExprCtx {
                int_params: &int_params,
                bool_params: &bool_params,
                slice_params: &slice_params,
                result_subst: None,
            };

            let mut req_props: Vec<String> = Vec::new();
            let mut static_req_props: Vec<String> = Vec::new();
            let mut ensures_exprs: Vec<&a::Expr> = Vec::new();

            for wp in &f.where_clause {
                match wp {
                    a::WherePredicate::Requires { expr, .. } => {
                        if let Some(prop) = expr_to_lean_prop(expr, &base_ctx) {
                            req_props.push(prop);
                        }
                    }
                    a::WherePredicate::StaticRequires { expr, .. } => {
                        if let Some(prop) = expr_to_lean_prop(expr, &base_ctx) {
                            static_req_props.push(prop);
                        }
                    }
                    a::WherePredicate::Ensures { expr, .. }
                    | a::WherePredicate::StaticEnsures { expr, .. } => {
                        ensures_exprs.push(expr);
                    }
                    _ => {}
                }
            }

            let mut req_hyps = hyps.clone();
            for (idx, rp) in req_props.iter().enumerate() {
                req_hyps.push((format!("_hreq_{idx}"), rp.clone()));
            }

            let emit_thm = |out: &mut String,
                            ob_id: &mut usize,
                            emitted_names: &mut Vec<String>,
                            doc: &str,
                            extra_hyps: &[(String, String)],
                            goal: &str| {
                let thm_name = format!("obligation_{}", *ob_id);
                writeln!(out, "-- function: {}::{}", abi_mod.module_name, f.name.name).unwrap();
                writeln!(out, "-- span: {}:{}:{}", source.name(), lc.line, lc.column).unwrap();
                writeln!(out, "-- obligation_id: {}", *ob_id).unwrap();
                writeln!(out, "/-- {doc} -/").unwrap();
                writeln!(out, "theorem {thm_name}").unwrap();
                for b in &binders {
                    writeln!(out, "    {b}").unwrap();
                }
                for (hname, hprop) in extra_hyps {
                    writeln!(out, "    ({hname} : {hprop})").unwrap();
                }
                writeln!(out, "    : {goal} := by").unwrap();
                writeln!(out, "  omega").unwrap();
                writeln!(out).unwrap();
                writeln!(out, "#print axioms {thm_name}").unwrap();
                writeln!(out).unwrap();
                emitted_names.push(thm_name);
                *ob_id += 1;
            };

            // (a) Explicit `static requires(...)` obligations discharged from type bounds + `requires`.
            for sq in &static_req_props {
                emit_thm(
                    &mut out,
                    &mut ob_id,
                    &mut emitted_names,
                    &format!("Static requires obligation for `{}`.", f.name.name),
                    &req_hyps,
                    sq,
                );
            }

            // (b) Explicit `ensures` / `static ensures` + automatic bounded-return no-overflow checks.
            if let Some(body) = &f.body
                && let Some(ret_expr) = extract_single_return_expr(body)
                && let Some(ret_lean) = expr_to_lean_int(ret_expr, &base_ctx)
            {
                let mut all_hyps = req_hyps.clone();
                for (idx, sq) in static_req_props.iter().enumerate() {
                    all_hyps.push((format!("_hsreq_{idx}"), sq.clone()));
                }

                if !ensures_exprs.is_empty() {
                    let ens_ctx = LeanExprCtx {
                        int_params: &int_params,
                        bool_params: &bool_params,
                        slice_params: &slice_params,
                        result_subst: Some(&ret_lean),
                    };
                    for eexpr in &ensures_exprs {
                        if let Some(goal) = expr_to_lean_prop(eexpr, &ens_ctx) {
                            emit_thm(
                                &mut out,
                                &mut ob_id,
                                &mut emitted_names,
                                &format!("Postcondition obligation for `{}`.", f.name.name),
                                &all_hyps,
                                &goal,
                            );
                        }
                    }
                }

                if let Some(ret_ty) = &f.ret_type
                    && let Some(rname) = type_expr_name(ret_ty)
                    && let Some((rlo, rhi)) = int_type_bounds(rname)
                {
                    let goal = format!("(({rlo} : Int) ≤ {ret_lean} ∧ {ret_lean} ≤ {rhi})");
                    emit_thm(
                        &mut out,
                        &mut ob_id,
                        &mut emitted_names,
                        &format!(
                            "Return range / no-overflow invariant for `{}` (`{rname}`).",
                            f.name.name
                        ),
                        &all_hyps,
                        &goal,
                    );
                }
            }
        }
        // (c) Bounded loop `loop(max = N)` termination ranking-function obligations (#43 P3.3).
        {
            let mut loop_bounds = Vec::new();
            collect_bounded_loop_limits(body, &mut loop_bounds);
            for (lidx, max_n) in loop_bounds.into_iter().enumerate() {
                if max_n > 0 {
                    let thm_name = format!("obligation_{ob_id}");
                    writeln!(out, "-- function: {}::{}", abi_mod.module_name, f.name.name).unwrap();
                    writeln!(out, "-- span: {}:{}:{}", source.name(), lc.line, lc.column).unwrap();
                    writeln!(out, "-- obligation_id: {ob_id}").unwrap();
                    writeln!(
                        out,
                        "/-- Bounded loop #{lidx} termination variant (max = {max_n}) for `{}`. -/",
                        f.name.name
                    )
                    .unwrap();
                    writeln!(out, "theorem {thm_name}").unwrap();
                    writeln!(out, "    (iter : I64)").unwrap();
                    writeln!(out, "    (_h_iter_lo : (0 : Int) ≤ iter.toInt)").unwrap();
                    writeln!(out, "    (_h_iter_hi : iter.toInt < ({max_n} : Int))").unwrap();
                    writeln!(
                        out,
                        "    : ((({max_n} : Int) - (iter.toInt + 1)) < (({max_n} : Int) - iter.toInt) ∧ (0 : Int) ≤ (({max_n} : Int) - (iter.toInt + 1))) := by"
                    )
                    .unwrap();
                    writeln!(out, "  omega").unwrap();
                    writeln!(out).unwrap();
                    writeln!(out, "#print axioms {thm_name}").unwrap();
                    writeln!(out).unwrap();
                    emitted_names.push(thm_name);
                    ob_id += 1;
                }
            }
        }
    }

    // (d) Bitfield `@bitfield(T)` / `@bits(offset, width)` bit-width range propositions (#43 P3.2).
    for item in &module_ast.items {
        let a::ItemKind::Struct(s) = &item.kind else {
            continue;
        };
        let bf_attr = item.attrs.iter().find(|at| at.name.name == "bitfield");
        let has_bits = s
            .fields
            .iter()
            .any(|fld| fld.attrs.iter().any(|at| at.name.name == "bits"));
        if bf_attr.is_none() && !has_bits {
            continue;
        }
        let backing_name = bf_attr
            .and_then(|at| at.args.first())
            .and_then(|e| match &e.kind {
                a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                    Some(segments[0].name.as_str())
                }
                _ => None,
            })
            .unwrap_or("u32");
        let total_bits: i128 = match backing_name {
            "u8" => 8,
            "u16" => 16,
            "u32" => 32,
            "u64" => 64,
            _ => continue,
        };
        let backing_max: i128 = (1i128 << (total_bits as u32)) - 1;
        for fld in &s.fields {
            let Some(ba) = fld.attrs.iter().find(|at| at.name.name == "bits") else {
                continue;
            };
            let off = ba
                .args
                .first()
                .and_then(extract_lean_const_i128)
                .unwrap_or(-1);
            let w = ba
                .args
                .get(1)
                .and_then(extract_lean_const_i128)
                .unwrap_or(0);
            if off < 0 || w <= 0 || off + w > total_bits || w >= 64 {
                continue;
            }
            let fmax: i128 = (1i128 << (w as u32)) - 1;
            let shift_mul: i128 = 1i128 << (off as u32);
            let thm_name = format!("obligation_{ob_id}");
            writeln!(
                out,
                "-- bitfield: {}::{}.{}",
                abi_mod.module_name, s.name.name, fld.name.name
            )
            .unwrap();
            writeln!(out, "-- obligation_id: {ob_id}").unwrap();
            writeln!(
                out,
                "/-- Bit-width range proposition for `{}.{}` (`@bits({off}, {w})` in `{backing_name}`). -/",
                s.name.name, fld.name.name
            )
            .unwrap();
            writeln!(out, "theorem {thm_name}").unwrap();
            writeln!(out, "    (val : I64)").unwrap();
            writeln!(out, "    (_h_val_lo : (0 : Int) ≤ val.toInt)").unwrap();
            writeln!(out, "    (_h_val_hi : val.toInt ≤ ({fmax} : Int))").unwrap();
            writeln!(
                out,
                "    : ((0 : Int) ≤ val.toInt * ({shift_mul} : Int) ∧ val.toInt * ({shift_mul} : Int) ≤ ({backing_max} : Int)) := by"
            )
            .unwrap();
            writeln!(out, "  omega").unwrap();
            writeln!(out).unwrap();
            writeln!(out, "#print axioms {thm_name}").unwrap();
            writeln!(out).unwrap();
            emitted_names.push(thm_name);
            ob_id += 1;
        }
    }

    if emitted_names.is_empty() {
        writeln!(out, "-- obligation_id: 0").unwrap();
        writeln!(out, "/-- Module structural sanity obligation. -/").unwrap();
        writeln!(out, "theorem obligation_0 : True := by").unwrap();
        writeln!(out, "  trivial").unwrap();
        writeln!(out).unwrap();
        writeln!(out, "#print axioms obligation_0").unwrap();
        writeln!(out).unwrap();
    }

    writeln!(out, "end FermixObligation").unwrap();
    out
}

fn extract_lean_const_i128(expr: &a::Expr) -> Option<i128> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(s)) => parse_int_literal(s),
        _ => None,
    }
}

fn collect_bounded_loop_limits(block: &a::Block, out: &mut Vec<i128>) {
    for stmt in &block.stmts {
        match &stmt.kind {
            a::StmtKind::Expr { expr, .. }
            | a::StmtKind::Let { value: expr, .. }
            | a::StmtKind::Var { value: expr, .. } => {
                collect_bounded_loop_limits_expr(expr, out);
            }
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_bounded_loop_limits_expr(tail, out);
    }
}

fn collect_bounded_loop_limits_expr(expr: &a::Expr, out: &mut Vec<i128>) {
    match &expr.kind {
        a::ExprKind::Loop { max_iters, body } => {
            if let Some(m) = max_iters
                && let Some(n) = extract_lean_const_i128(m)
            {
                out.push(n);
            }
            collect_bounded_loop_limits(body, out);
        }
        a::ExprKind::Block(b) | a::ExprKind::Raw { body: b, .. } => {
            collect_bounded_loop_limits(b, out);
        }
        a::ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_bounded_loop_limits(then_branch, out);
            if let Some(eb) = else_branch {
                collect_bounded_loop_limits_expr(eb, out);
            }
        }
        a::ExprKind::While { body, .. } | a::ExprKind::For { body, .. } => {
            collect_bounded_loop_limits(body, out);
        }
        _ => {}
    }
}
