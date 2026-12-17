//! Lowers `fermix-syntax` AST into `fermix-check` extended HIR for static ownership,
//! capability, uninitialized-buffer, `where` contract, exhaustive `match` (`E3005`),
//! and `interface`/`impl` (`E3006`) verification.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fermix_check::hir as h;
use fermix_check::span::Span as HSpan;
use fermix_syntax::ast as a;
use fermix_syntax::span::{SourceFile, Span as ASpan};

struct HirCtx<'a> {
    source: &'a SourceFile,
    struct_fields: HashMap<String, HashMap<String, h::Type>>,
    enum_names: HashSet<String>,
    enum_variants: HashMap<String, HashMap<String, Vec<h::Type>>>,
    unit_variant_owners: HashMap<String, String>,
    interface_names: HashSet<String>,
    interface_methods: HashMap<(String, String), (Vec<h::Type>, h::Type)>,
    impl_pairs: HashSet<(String, String)>,
    impl_methods: HashMap<(String, String), (Vec<h::Type>, h::Type)>,
    fn_params: HashMap<String, Vec<h::Type>>,
    fn_ret_types: HashMap<String, h::Type>,
    consts: HashMap<String, (h::Type, h::Literal)>,
    int_consts: HashMap<String, i128>,
    locals: HashMap<String, h::Type>,
    cur_ok_ty: h::Type,
    cur_err_ty: Option<h::Type>,
}

/// Extracts definition-site generic checking input directly from parsed AST
/// **before** monomorphization (ADR-02).
pub fn lower_generic_check_input(
    source: &SourceFile,
    file: &a::ModuleFile,
) -> fermix_check::GenericCheckInput {
    let mut enum_names: HashSet<String> = HashSet::new();
    let mut interface_names: HashSet<String> = HashSet::new();
    for item in &file.items {
        match &item.kind {
            a::ItemKind::Enum(e) => {
                enum_names.insert(e.name.name.clone());
            }
            a::ItemKind::Interface(i) => {
                interface_names.insert(i.name.name.clone());
            }
            _ => {}
        }
    }

    let mut interfaces = Vec::new();
    let mut impl_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut generic_fns = Vec::new();
    let mut instantiations = Vec::new();

    for item in &file.items {
        match &item.kind {
            a::ItemKind::Interface(iface) => {
                let mut methods = Vec::new();
                for sub in &iface.items {
                    if let a::ItemKind::Fn(f) = &sub.kind {
                        let params = f
                            .params
                            .iter()
                            .map(|p| h::Param {
                                name: p.name.name.clone(),
                                mode: lower_param_mode(p.mode),
                                ty: lower_type(&p.ty, &enum_names, &interface_names),
                                span: map_span(source, p.span),
                            })
                            .collect();
                        methods.push(h::InterfaceMethodSig {
                            name: f.name.name.clone(),
                            params,
                            ret_ty: lower_fn_ret_type(f, &enum_names, &interface_names),
                            span: map_span(source, f.span),
                        });
                    }
                }
                interfaces.push(h::InterfaceDef {
                    name: iface.name.name.clone(),
                    methods,
                    span: map_span(source, iface.span),
                });
            }
            a::ItemKind::Impl(imp) => {
                if let Some(iface_ty) = &imp.interface {
                    let iface_name = type_expr_last_ident(iface_ty);
                    let target_type = type_expr_last_ident(&imp.target);
                    impl_pairs.insert((iface_name, target_type));
                }
            }
            a::ItemKind::Fn(f) => {
                if !f.generics.is_empty() {
                    let type_params: Vec<String> = f
                        .generics
                        .iter()
                        .filter(|g| !g.is_comptime)
                        .map(|g| g.name.name.clone())
                        .collect();
                    let tp_set: HashSet<&str> = type_params.iter().map(String::as_str).collect();
                    let mut bounds: BTreeMap<String, Vec<(String, HSpan)>> = BTreeMap::new();
                    for wp in &f.where_clause {
                        if let a::WherePredicate::TypeBound {
                            target,
                            bounds: bpaths,
                            span,
                        } = wp
                        {
                            let tp_name = target
                                .segments
                                .last()
                                .map(|s| s.name.clone())
                                .unwrap_or_default();
                            let entry = bounds.entry(tp_name).or_default();
                            for bp in bpaths {
                                if let Some(last) = bp.segments.last() {
                                    entry.push((last.name.clone(), map_span(source, *span)));
                                }
                            }
                        }
                    }

                    let mut param_tp_map: HashMap<String, String> = HashMap::new();
                    for p in &f.params {
                        let ty_name = type_expr_last_ident(&p.ty);
                        if tp_set.contains(ty_name.as_str()) {
                            param_tp_map.insert(p.name.name.clone(), ty_name);
                        }
                    }

                    let mut method_calls = Vec::new();
                    if let Some(body) = &f.body {
                        collect_generic_method_calls(
                            source,
                            body,
                            &param_tp_map,
                            &mut method_calls,
                        );
                    }

                    generic_fns.push(fermix_check::GenericFnSpec {
                        name: f.name.name.clone(),
                        type_params,
                        bounds,
                        method_calls,
                        span: map_span(source, f.span),
                    });
                }
                if let Some(body) = &f.body {
                    collect_generic_instantiations(source, body, &mut instantiations);
                }
            }
            _ => {}
        }
    }

    fermix_check::GenericCheckInput {
        interfaces,
        impl_pairs,
        generic_fns,
        instantiations,
    }
}

fn collect_generic_method_calls(
    source: &SourceFile,
    block: &a::Block,
    param_tp_map: &HashMap<String, String>,
    out: &mut Vec<fermix_check::GenericMethodCallSite>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            a::StmtKind::Let { value, .. } | a::StmtKind::Var { value, .. } => {
                collect_generic_method_calls_expr(source, value, param_tp_map, out);
            }
            a::StmtKind::Expr { expr, .. } => {
                collect_generic_method_calls_expr(source, expr, param_tp_map, out);
            }
            a::StmtKind::Defer { body } => {
                collect_generic_method_calls_expr(source, body, param_tp_map, out);
            }
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_generic_method_calls_expr(source, tail, param_tp_map, out);
    }
}

fn collect_generic_method_calls_expr(
    source: &SourceFile,
    expr: &a::Expr,
    param_tp_map: &HashMap<String, String>,
    out: &mut Vec<fermix_check::GenericMethodCallSite>,
) {
    match &expr.kind {
        a::ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            if let a::ExprKind::Path { segments, .. } = &receiver.kind
                && segments.len() == 1
                && let Some(tp) = param_tp_map.get(&segments[0].name)
            {
                out.push(fermix_check::GenericMethodCallSite {
                    receiver_param: segments[0].name.clone(),
                    type_param: tp.clone(),
                    method_name: method.name.clone(),
                    arg_count: args.len(),
                    span: map_span(source, expr.span),
                });
            }
            collect_generic_method_calls_expr(source, receiver, param_tp_map, out);
            for arg in args {
                collect_generic_method_calls_expr(source, &arg.expr, param_tp_map, out);
            }
        }
        a::ExprKind::Binary { lhs, rhs, .. } => {
            collect_generic_method_calls_expr(source, lhs, param_tp_map, out);
            collect_generic_method_calls_expr(source, rhs, param_tp_map, out);
        }
        a::ExprKind::Unary { expr: inner, .. }
        | a::ExprKind::Cast { expr: inner, .. }
        | a::ExprKind::Try { expr: inner }
        | a::ExprKind::Fail { error: inner }
        | a::ExprKind::Yield { value: inner, .. } => {
            collect_generic_method_calls_expr(source, inner, param_tp_map, out);
        }
        a::ExprKind::Return { value } | a::ExprKind::Break { value } => {
            if let Some(v) = value {
                collect_generic_method_calls_expr(source, v, param_tp_map, out);
            }
        }
        a::ExprKind::Call { callee, args } => {
            collect_generic_method_calls_expr(source, callee, param_tp_map, out);
            for arg in args {
                collect_generic_method_calls_expr(source, &arg.expr, param_tp_map, out);
            }
        }
        a::ExprKind::Block(b)
        | a::ExprKind::Loop { body: b, .. }
        | a::ExprKind::Raw { body: b, .. } => {
            collect_generic_method_calls(source, b, param_tp_map, out);
        }
        a::ExprKind::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_generic_method_calls_expr(source, cond, param_tp_map, out);
            collect_generic_method_calls(source, then_branch, param_tp_map, out);
            if let Some(eb) = else_branch {
                collect_generic_method_calls_expr(source, eb, param_tp_map, out);
            }
        }
        a::ExprKind::While { cond, body } => {
            collect_generic_method_calls_expr(source, cond, param_tp_map, out);
            collect_generic_method_calls(source, body, param_tp_map, out);
        }
        a::ExprKind::For { iter, body, .. } => {
            collect_generic_method_calls_expr(source, iter, param_tp_map, out);
            collect_generic_method_calls(source, body, param_tp_map, out);
        }
        _ => {}
    }
}

fn collect_generic_instantiations(
    source: &SourceFile,
    block: &a::Block,
    out: &mut Vec<fermix_check::GenericInstantiationSite>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            a::StmtKind::Let { value, .. } | a::StmtKind::Var { value, .. } => {
                collect_generic_instantiations_expr(source, value, out);
            }
            a::StmtKind::Expr { expr, .. } => {
                collect_generic_instantiations_expr(source, expr, out);
            }
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_generic_instantiations_expr(source, tail, out);
    }
}

fn collect_generic_instantiations_expr(
    source: &SourceFile,
    expr: &a::Expr,
    out: &mut Vec<fermix_check::GenericInstantiationSite>,
) {
    match &expr.kind {
        a::ExprKind::Call { callee, args } => {
            if let a::ExprKind::Path {
                segments,
                type_args,
            } = &callee.kind
                && !type_args.is_empty()
                && let Some(last) = segments.last()
            {
                let concrete: Vec<String> = type_args
                    .iter()
                    .filter_map(|ta| match ta {
                        a::TypeArg::Type(ty) => Some(type_expr_last_ident(ty)),
                        a::TypeArg::ConstExpr(_) => None,
                    })
                    .collect();
                if !concrete.is_empty() {
                    out.push(fermix_check::GenericInstantiationSite {
                        callee: last.name.clone(),
                        concrete_type_args: concrete,
                        span: map_span(source, expr.span),
                    });
                }
            }
            for arg in args {
                collect_generic_instantiations_expr(source, &arg.expr, out);
            }
        }
        a::ExprKind::Binary { lhs, rhs, .. } => {
            collect_generic_instantiations_expr(source, lhs, out);
            collect_generic_instantiations_expr(source, rhs, out);
        }
        a::ExprKind::Return { value } | a::ExprKind::Break { value } => {
            if let Some(v) = value {
                collect_generic_instantiations_expr(source, v, out);
            }
        }
        a::ExprKind::Block(b) | a::ExprKind::Loop { body: b, .. } => {
            collect_generic_instantiations(source, b, out);
        }
        a::ExprKind::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_generic_instantiations_expr(source, cond, out);
            collect_generic_instantiations(source, then_branch, out);
            if let Some(eb) = else_branch {
                collect_generic_instantiations_expr(source, eb, out);
            }
        }
        _ => {}
    }
}

#[allow(dead_code)]
pub fn lower_module_to_extended_hir(
    source: &SourceFile,
    file: &a::ModuleFile,
) -> h::ExtendedModule {
    lower_module_to_extended_hir_v02(source, file).0
}

pub fn lower_module_to_extended_hir_v02(
    source: &SourceFile,
    file: &a::ModuleFile,
) -> (h::ExtendedModule, h::V02ModuleMeta) {
    let name = file
        .module_decl
        .as_ref()
        .map(|m| {
            m.path
                .iter()
                .map(|id| id.name.as_str())
                .collect::<Vec<_>>()
                .join(".")
        })
        .unwrap_or_else(|| "main".to_string());

    // Pre-pass: collect enum and interface names so type lowering distinguishes Struct/Enum/Interface.
    let mut enum_names: HashSet<String> = HashSet::new();
    let mut interface_names: HashSet<String> = HashSet::new();
    for item in &file.items {
        match &item.kind {
            a::ItemKind::Enum(e) => {
                enum_names.insert(e.name.name.clone());
            }
            a::ItemKind::Interface(i) => {
                interface_names.insert(i.name.name.clone());
            }
            _ => {}
        }
    }

    let mut consts: HashMap<String, (h::Type, h::Literal)> = HashMap::new();
    let mut int_consts: HashMap<String, i128> = HashMap::new();
    for item in &file.items {
        if let a::ItemKind::Const(c) = &item.kind {
            let cty = lower_type_with_consts(&c.ty, &enum_names, &interface_names, &int_consts);
            if let Some((lit, int_val)) = eval_hir_const(&c.value, &cty, &consts, &int_consts) {
                consts.insert(c.name.name.clone(), (cty, lit));
                if let Some(iv) = int_val {
                    int_consts.insert(c.name.name.clone(), iv);
                }
            }
        }
    }

    let mut struct_fields: HashMap<String, HashMap<String, h::Type>> = HashMap::new();
    let mut enum_variants: HashMap<String, HashMap<String, Vec<h::Type>>> = HashMap::new();
    let mut unit_variant_owners: HashMap<String, String> = HashMap::new();
    let mut interface_methods: HashMap<(String, String), (Vec<h::Type>, h::Type)> = HashMap::new();
    let mut impl_pairs: HashSet<(String, String)> = HashSet::new();
    let mut impl_methods: HashMap<(String, String), (Vec<h::Type>, h::Type)> = HashMap::new();
    let mut fn_params: HashMap<String, Vec<h::Type>> = HashMap::new();
    let mut fn_ret_types: HashMap<String, h::Type> = HashMap::new();

    let mut structs = Vec::new();
    let mut enums = Vec::new();
    let mut interfaces = Vec::new();
    let mut synth_decls: Vec<h::FnDef> = Vec::new();

    for item in &file.items {
        match &item.kind {
            a::ItemKind::Struct(s) => {
                let mut fmap = HashMap::new();
                let mut fields = Vec::new();
                for f in &s.fields {
                    let ty = lower_type(&f.ty, &enum_names, &interface_names);
                    fmap.insert(f.name.name.clone(), ty.clone());
                    fields.push(h::FieldDef {
                        name: f.name.name.clone(),
                        ty,
                        span: map_span(source, f.span),
                    });
                }
                struct_fields.insert(s.name.name.clone(), fmap);
                structs.push(h::StructDef {
                    name: s.name.name.clone(),
                    is_resilient: s.layout == a::LayoutModifier::Resilient,
                    fields,
                    span: map_span(source, s.span),
                });
            }
            a::ItemKind::Enum(e) => {
                let mut vmap = HashMap::new();
                let mut hvariants = Vec::new();
                for v in &e.variants {
                    let payload: Vec<h::Type> = match &v.payload {
                        a::VariantPayload::Unit => {
                            unit_variant_owners.insert(v.name.name.clone(), e.name.name.clone());
                            Vec::new()
                        }
                        a::VariantPayload::Tuple(tys) => tys
                            .iter()
                            .map(|t| lower_type(t, &enum_names, &interface_names))
                            .collect(),
                        a::VariantPayload::Struct(fields) => fields
                            .iter()
                            .map(|f| lower_type(&f.ty, &enum_names, &interface_names))
                            .collect(),
                    };
                    vmap.insert(v.name.name.clone(), payload.clone());
                    hvariants.push(h::EnumVariantDef {
                        name: v.name.name.clone(),
                        payload,
                        span: map_span(source, v.span),
                    });
                }
                enum_variants.insert(e.name.name.clone(), vmap);
                enums.push(h::EnumDef {
                    name: e.name.name.clone(),
                    variants: hvariants,
                    span: map_span(source, e.span),
                });
            }
            a::ItemKind::Interface(iface) => {
                let mut hmethods = Vec::new();
                for sub in &iface.items {
                    if let a::ItemKind::Fn(f) = &sub.kind {
                        let params: Vec<h::Param> = f
                            .params
                            .iter()
                            .map(|p| h::Param {
                                name: p.name.name.clone(),
                                mode: lower_param_mode(p.mode),
                                ty: lower_type(&p.ty, &enum_names, &interface_names),
                                span: map_span(source, p.span),
                            })
                            .collect();
                        let ret_ty = lower_fn_ret_type(f, &enum_names, &interface_names);
                        let non_self_params: Vec<h::Type> =
                            params.iter().skip(1).map(|p| p.ty.clone()).collect();
                        interface_methods.insert(
                            (iface.name.name.clone(), f.name.name.clone()),
                            (non_self_params, ret_ty.clone()),
                        );

                        // Synthesize declaration-only stub for dynamic method calls on `dyn Interface`.
                        let stub_name =
                            format!("__fermix_iface_{}_{}", iface.name.name, f.name.name);
                        let mut stub_params = Vec::with_capacity(params.len());
                        for (idx, p) in params.iter().enumerate() {
                            let mut sp = p.clone();
                            if idx == 0 && sp.name == "self" {
                                sp.ty = h::Type::Interface(iface.name.name.clone());
                            }
                            stub_params.push(sp);
                        }
                        fn_params.insert(
                            stub_name.clone(),
                            stub_params.iter().map(|p| p.ty.clone()).collect(),
                        );
                        fn_ret_types.insert(stub_name.clone(), ret_ty.clone());
                        synth_decls.push(h::FnDef {
                            name: stub_name,
                            abi: h::FnAbi::Fermix,
                            params: stub_params,
                            ret_ty: ret_ty.clone(),
                            using: Vec::new(),
                            where_clauses: Vec::new(),
                            body: None,
                            span: map_span(source, f.span),
                        });

                        hmethods.push(h::InterfaceMethodSig {
                            name: f.name.name.clone(),
                            params,
                            ret_ty,
                            span: map_span(source, f.span),
                        });
                    }
                }
                interfaces.push(h::InterfaceDef {
                    name: iface.name.name.clone(),
                    methods: hmethods,
                    span: map_span(source, iface.span),
                });
            }
            a::ItemKind::Impl(imp) => {
                let target_name = type_expr_last_ident(&imp.target);
                if let Some(iface_ty) = &imp.interface {
                    let iface_name = type_expr_last_ident(iface_ty);
                    impl_pairs.insert((iface_name.clone(), target_name.clone()));

                    // Synthesize declaration-only coercion stub: `Concrete -> Interface`.
                    let target_hty = if enum_names.contains(&target_name) {
                        h::Type::Enum(target_name.clone())
                    } else {
                        h::Type::Struct(target_name.clone())
                    };
                    let coerce_name = format!("__fermix_coerce_{iface_name}_{target_name}");
                    if iface_name != "Drop" {
                        let span = map_span(source, imp.span);
                        fn_params.insert(coerce_name.clone(), vec![target_hty.clone()]);
                        fn_ret_types
                            .insert(coerce_name.clone(), h::Type::Interface(iface_name.clone()));
                        synth_decls.push(h::FnDef {
                            name: coerce_name,
                            abi: h::FnAbi::Fermix,
                            params: vec![h::Param {
                                name: "val".to_string(),
                                mode: h::ParamMode::Let,
                                ty: target_hty,
                                span: span.clone(),
                            }],
                            ret_ty: h::Type::Interface(iface_name),
                            using: Vec::new(),
                            where_clauses: Vec::new(),
                            body: None,
                            span,
                        });
                    }
                }
                for sub in &imp.items {
                    if let a::ItemKind::Fn(f) = &sub.kind {
                        let params: Vec<h::Param> = f
                            .params
                            .iter()
                            .map(|p| h::Param {
                                name: p.name.name.clone(),
                                mode: lower_param_mode(p.mode),
                                ty: lower_type(&p.ty, &enum_names, &interface_names),
                                span: map_span(source, p.span),
                            })
                            .collect();
                        let ret_ty = lower_fn_ret_type(f, &enum_names, &interface_names);
                        let non_self: Vec<h::Type> =
                            params.iter().skip(1).map(|p| p.ty.clone()).collect();
                        impl_methods.insert(
                            (target_name.clone(), f.name.name.clone()),
                            (non_self, ret_ty.clone()),
                        );
                        let stub_name = format!("__fermix_impl_{}_{}", target_name, f.name.name);
                        fn_params.insert(
                            stub_name.clone(),
                            params.iter().map(|p| p.ty.clone()).collect(),
                        );
                        fn_ret_types.insert(stub_name.clone(), ret_ty.clone());
                        synth_decls.push(h::FnDef {
                            name: stub_name,
                            abi: h::FnAbi::Fermix,
                            params,
                            ret_ty,
                            using: Vec::new(),
                            where_clauses: Vec::new(),
                            body: None,
                            span: map_span(source, f.span),
                        });
                    }
                }
            }
            a::ItemKind::Fn(f) => {
                fn_params.insert(
                    f.name.name.clone(),
                    f.params
                        .iter()
                        .map(|p| lower_type(&p.ty, &enum_names, &interface_names))
                        .collect(),
                );
                fn_ret_types.insert(
                    f.name.name.clone(),
                    lower_fn_ret_type(f, &enum_names, &interface_names),
                );
            }
            a::ItemKind::Subscript(s) => {
                fn_params.insert(
                    s.name.name.clone(),
                    s.params
                        .iter()
                        .map(|p| lower_type(&p.ty, &enum_names, &interface_names))
                        .collect(),
                );
                let yty = lower_type(&s.yield_type, &enum_names, &interface_names);
                fn_ret_types.insert(
                    s.name.name.clone(),
                    if s.yield_mode == a::ParamMode::Inout {
                        h::Type::BorrowedRef {
                            mutable: true,
                            inner: Box::new(yty),
                        }
                    } else {
                        yty
                    },
                );
            }
            _ => {}
        }
    }

    let mut ctx = HirCtx {
        source,
        struct_fields,
        enum_names,
        enum_variants,
        unit_variant_owners,
        interface_names,
        interface_methods,
        impl_pairs,
        impl_methods,
        fn_params,
        fn_ret_types,
        consts,
        int_consts,
        locals: HashMap::new(),
        cur_ok_ty: h::Type::Unit,
        cur_err_ty: None,
    };

    let mut functions = synth_decls;
    let mut impls = Vec::new();
    let mut v02_meta = h::V02ModuleMeta::default();

    for item in &file.items {
        if item.is_must_use() {
            match &item.kind {
                a::ItemKind::Fn(f) => {
                    v02_meta.must_use_fns.insert(f.name.name.clone());
                }
                a::ItemKind::Struct(s) => {
                    v02_meta.must_use_types.insert(s.name.name.clone());
                }
                a::ItemKind::Enum(e) => {
                    v02_meta.must_use_types.insert(e.name.name.clone());
                }
                _ => {}
            }
        }
        // Collect `@no_recursion`, `@bitfield(T)` / `@packed` + `@bits`, and `@mmio(addr, RO|WO|RW)` (#43 P3.2 / P3.3).
        match &item.kind {
            a::ItemKind::Fn(f) => {
                if item.attrs.iter().any(|at| at.name.name == "no_recursion") {
                    v02_meta.no_recursion_fns.insert(f.name.name.clone());
                }
            }
            a::ItemKind::Struct(s) => {
                let bf_attr = item.attrs.iter().find(|at| at.name.name == "bitfield");
                let has_bits = s
                    .fields
                    .iter()
                    .any(|fld| fld.attrs.iter().any(|at| at.name.name == "bits"));
                if bf_attr.is_some() || has_bits {
                    let backing_ty = bf_attr
                        .and_then(|at| at.args.first())
                        .and_then(parse_attr_type_name)
                        .unwrap_or_else(|| {
                            s.fields
                                .first()
                                .map(|f| lower_type(&f.ty, &ctx.enum_names, &ctx.interface_names))
                                .unwrap_or(h::Type::U32)
                        });
                    let mut bf_fields = Vec::new();
                    for fld in &s.fields {
                        if let Some(ba) = fld.attrs.iter().find(|at| at.name.name == "bits") {
                            let off = ba.args.first().and_then(eval_attr_const_i64).unwrap_or(-1);
                            let width = ba.args.get(1).and_then(eval_attr_const_i64).unwrap_or(0);
                            bf_fields.push(h::BitfieldFieldSpec {
                                field_name: fld.name.name.clone(),
                                offset: off,
                                width,
                                span: map_span(source, ba.span),
                            });
                        }
                    }
                    v02_meta.bitfield_structs.insert(
                        s.name.name.clone(),
                        h::BitfieldStructSpec {
                            struct_name: s.name.name.clone(),
                            backing_ty,
                            fields: bf_fields,
                            span: map_span(source, s.span),
                        },
                    );
                }
            }
            a::ItemKind::Const(c) => {
                if let Some(ma) = item.attrs.iter().find(|at| at.name.name == "mmio") {
                    let addr = ma.args.first().and_then(eval_attr_const_u64).unwrap_or(0);
                    let access_opt = ma.args.get(1).and_then(parse_mmio_access_expr);
                    let val_ty = lower_type(&c.ty, &ctx.enum_names, &ctx.interface_names);
                    v02_meta.mmio_regs.insert(
                        c.name.name.clone(),
                        h::MmioRegSpec {
                            name: c.name.name.clone(),
                            addr,
                            access: access_opt.unwrap_or(h::MmioAccess::Rw),
                            access_valid: access_opt.is_some(),
                            val_ty,
                            span: map_span(source, c.span),
                        },
                    );
                }
            }
            _ => {}
        }
        match &item.kind {
            a::ItemKind::Fn(f) => {
                let mut clause_idx = 0usize;
                for wp in &f.where_clause {
                    if lower_where_predicate(source, wp).is_some() {
                        if matches!(
                            wp,
                            a::WherePredicate::StaticRequires { .. }
                                | a::WherePredicate::StaticEnsures { .. }
                        ) {
                            v02_meta
                                .static_contract_clauses
                                .insert((f.name.name.clone(), clause_idx));
                        }
                        clause_idx += 1;
                    }
                }
                let abi = if item.is_extern_c() {
                    h::FnAbi::ExternC
                } else if item.is_export_c() {
                    h::FnAbi::ExportC
                } else {
                    h::FnAbi::Fermix
                };
                functions.push(ctx.lower_fn(f, abi));
            }
            a::ItemKind::Subscript(s) => {
                let mut clause_idx = 0usize;
                let mut where_clauses = Vec::new();
                for wp in &s.where_clause {
                    if let Some(clause) = lower_where_predicate(source, wp) {
                        if matches!(
                            wp,
                            a::WherePredicate::StaticRequires { .. }
                                | a::WherePredicate::StaticEnsures { .. }
                        ) {
                            v02_meta
                                .static_contract_clauses
                                .insert((s.name.name.clone(), clause_idx));
                        }
                        where_clauses.push(clause);
                        clause_idx += 1;
                    }
                }
                let yield_ty = lower_type(&s.yield_type, &ctx.enum_names, &ctx.interface_names);
                ctx.locals.clear();
                ctx.cur_ok_ty = yield_ty.clone();
                ctx.cur_err_ty = None;
                let mut params = Vec::new();
                for p in &s.params {
                    let hty = lower_type(&p.ty, &ctx.enum_names, &ctx.interface_names);
                    ctx.locals.insert(p.name.name.clone(), hty.clone());
                    params.push(h::Param {
                        name: p.name.name.clone(),
                        mode: lower_param_mode(p.mode),
                        ty: hty,
                        span: map_span(source, p.span),
                    });
                }
                let using = s
                    .using_clause
                    .iter()
                    .map(|cap| {
                        let name = type_expr_last_ident(&cap.ty);
                        match name.to_ascii_lowercase().as_str() {
                            "alloc" | "allocator" => h::Capability::Alloc,
                            "io" | "ioring" => h::Capability::Io,
                            "ffi" => h::Capability::Ffi,
                            "mem" => h::Capability::Mem,
                            "asm" => h::Capability::Asm,
                            "spawn" => h::Capability::Spawn,
                            other => h::Capability::Custom(other.to_string()),
                        }
                    })
                    .collect();
                let body = s.body.as_ref().map(|b| ctx.lower_block(b));
                v02_meta.subscripts.push(h::SubscriptDef {
                    name: s.name.name.clone(),
                    params,
                    yield_mode: lower_param_mode(s.yield_mode),
                    yield_ty,
                    using,
                    where_clauses,
                    body,
                    span: map_span(source, s.span),
                });
            }
            a::ItemKind::Impl(imp) => {
                if let Some(iface_ty) = &imp.interface {
                    let interface_name = type_expr_last_ident(iface_ty);
                    let target_type = type_expr_last_ident(&imp.target);
                    let mut methods = Vec::new();
                    for sub in &imp.items {
                        if let a::ItemKind::Fn(f) = &sub.kind {
                            methods.push(ctx.lower_fn(f, h::FnAbi::Fermix));
                        }
                    }
                    impls.push(h::ImplDef {
                        interface_name,
                        target_type,
                        methods,
                        span: map_span(source, imp.span),
                    });
                }
            }
            _ => {}
        }
    }

    (
        h::ExtendedModule {
            module: h::Module {
                name,
                structs,
                functions,
            },
            enums,
            interfaces,
            impls,
        },
        v02_meta,
    )
}

fn type_expr_last_ident(ty: &a::TypeExpr) -> String {
    match &ty.kind {
        a::TypeKind::Path(p) => p
            .segments
            .last()
            .map(|s| s.name.clone())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn lower_param_mode(mode: a::ParamMode) -> h::ParamMode {
    match mode {
        a::ParamMode::Let | a::ParamMode::Comptime => h::ParamMode::Let,
        a::ParamMode::Inout => h::ParamMode::Inout,
        a::ParamMode::Sink => h::ParamMode::Sink,
    }
}

fn lower_fn_ret_type(
    f: &a::FnDecl,
    enum_names: &HashSet<String>,
    interface_names: &HashSet<String>,
) -> h::Type {
    let ok_ty = f
        .ret_type
        .as_ref()
        .map(|t| lower_type(t, enum_names, interface_names))
        .unwrap_or(h::Type::Unit);
    match &f.error_type {
        Some(err_ty) => h::Type::Fallible {
            ok: Box::new(ok_ty),
            err: Box::new(lower_type(err_ty, enum_names, interface_names)),
        },
        None => ok_ty,
    }
}

fn map_span(source: &SourceFile, span: ASpan) -> HSpan {
    let lc = source.line_col(span.start);
    HSpan::new(source.name(), span.start, span.end, lc.line, lc.column)
}

fn lower_type(
    ty: &a::TypeExpr,
    enum_names: &HashSet<String>,
    interface_names: &HashSet<String>,
) -> h::Type {
    let empty = HashMap::new();
    lower_type_with_consts(ty, enum_names, interface_names, &empty)
}

fn lower_type_with_consts(
    ty: &a::TypeExpr,
    enum_names: &HashSet<String>,
    interface_names: &HashSet<String>,
    int_consts: &HashMap<String, i128>,
) -> h::Type {
    match &ty.kind {
        a::TypeKind::Unit => h::Type::Unit,
        a::TypeKind::Slice { elem } => h::Type::Slice(Box::new(lower_type_with_consts(
            elem,
            enum_names,
            interface_names,
            int_consts,
        ))),
        a::TypeKind::Array { elem, len } => h::Type::Array {
            elem: Box::new(lower_type_with_consts(
                elem,
                enum_names,
                interface_names,
                int_consts,
            )),
            len: eval_const_usize_with_consts(len, int_consts).unwrap_or(0),
        },
        a::TypeKind::RawPtr { is_mut, target } => h::Type::RawPtr {
            mutable: *is_mut,
            inner: Box::new(lower_type_with_consts(
                target,
                enum_names,
                interface_names,
                int_consts,
            )),
        },
        a::TypeKind::Fn {
            params, ret_type, ..
        } => {
            let h_params = params
                .iter()
                .map(|fp| {
                    let mode = match fp.mode {
                        a::ParamMode::Let | a::ParamMode::Comptime => h::ParamMode::Let,
                        a::ParamMode::Inout => h::ParamMode::Inout,
                        a::ParamMode::Sink => h::ParamMode::Sink,
                    };
                    (
                        mode,
                        lower_type_with_consts(&fp.ty, enum_names, interface_names, int_consts),
                    )
                })
                .collect();
            let h_ret = ret_type
                .as_deref()
                .map(|t| lower_type_with_consts(t, enum_names, interface_names, int_consts))
                .unwrap_or(h::Type::Unit);
            h::Type::FnPtr {
                params: h_params,
                ret_ty: Box::new(h_ret),
            }
        }
        a::TypeKind::Path(path) => {
            let last = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            match last {
                "unit" | "void" => h::Type::Unit,
                "bool" => h::Type::Bool,
                "i8" => h::Type::I8,
                "i16" => h::Type::I16,
                "i32" => h::Type::I32,
                "i64" => h::Type::I64,
                "isize" => h::Type::Isize,
                "u8" => h::Type::U8,
                "u16" => h::Type::U16,
                "u32" => h::Type::U32,
                "u64" => h::Type::U64,
                "usize" => h::Type::Usize,
                "f32" => h::Type::F32,
                "f64" => h::Type::F64,
                "str" | "Str" => h::Type::Str,
                "Slice" => {
                    let elem = path
                        .args
                        .first()
                        .and_then(|arg| match arg {
                            a::TypeArg::Type(t) => Some(lower_type_with_consts(
                                t,
                                enum_names,
                                interface_names,
                                int_consts,
                            )),
                            _ => None,
                        })
                        .unwrap_or(h::Type::I32);
                    h::Type::Slice(Box::new(elem))
                }
                "UninitBuf" => {
                    let elem = path
                        .args
                        .first()
                        .and_then(|arg| match arg {
                            a::TypeArg::Type(t) => Some(lower_type_with_consts(
                                t,
                                enum_names,
                                interface_names,
                                int_consts,
                            )),
                            _ => None,
                        })
                        .unwrap_or(h::Type::I32);
                    let len = path.args.get(1).and_then(|arg| match arg {
                        a::TypeArg::ConstExpr(e) => eval_const_usize_with_consts(e, int_consts),
                        _ => None,
                    });
                    h::Type::UninitBuf {
                        elem: Box::new(elem),
                        len,
                    }
                }
                other => {
                    if enum_names.contains(other) {
                        h::Type::Enum(other.to_string())
                    } else if interface_names.contains(other) {
                        h::Type::Interface(other.to_string())
                    } else {
                        h::Type::Struct(other.to_string())
                    }
                }
            }
        }
        _ => h::Type::Unit,
    }
}

fn eval_const_usize_with_consts(
    expr: &a::Expr,
    int_consts: &HashMap<String, i128>,
) -> Option<usize> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(raw)) => {
            parse_int_lit(raw).and_then(|v| usize::try_from(v).ok())
        }
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => int_consts
            .get(&segments[0].name)
            .and_then(|&v| usize::try_from(v).ok()),
        _ => None,
    }
}

fn eval_hir_const(
    expr: &a::Expr,
    ty: &h::Type,
    consts: &HashMap<String, (h::Type, h::Literal)>,
    int_consts: &HashMap<String, i128>,
) -> Option<(h::Literal, Option<i128>)> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Bool(b)) => Some((h::Literal::Bool(*b), None)),
        a::ExprKind::Literal(a::Literal::String(s)) => Some((h::Literal::Str(s.clone()), None)),
        a::ExprKind::Literal(a::Literal::Char(c)) => {
            let v = *c as i128;
            Some((int_to_hir_lit(v, ty), Some(v)))
        }
        a::ExprKind::Literal(a::Literal::Int(raw)) => {
            let v = parse_int_lit(raw)?;
            Some((int_to_hir_lit(v, ty), Some(v)))
        }
        a::ExprKind::Literal(a::Literal::Float(raw)) => {
            let clean = raw.replace('_', "");
            match ty {
                h::Type::F32 => Some((h::Literal::f32(clean.parse::<f32>().ok()?), None)),
                _ => Some((h::Literal::f64(clean.parse::<f64>().ok()?), None)),
            }
        }
        a::ExprKind::Unary {
            op: a::UnaryOp::Neg,
            expr: inner,
        } => match &inner.kind {
            a::ExprKind::Literal(a::Literal::Int(raw)) => {
                let v = -parse_int_lit(raw)?;
                Some((int_to_hir_lit(v, ty), Some(v)))
            }
            a::ExprKind::Literal(a::Literal::Float(raw)) => {
                let clean = raw.replace('_', "");
                match ty {
                    h::Type::F32 => Some((h::Literal::f32(-clean.parse::<f32>().ok()?), None)),
                    _ => Some((h::Literal::f64(-clean.parse::<f64>().ok()?), None)),
                }
            }
            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                let v = -(*int_consts.get(&segments[0].name)?);
                Some((int_to_hir_lit(v, ty), Some(v)))
            }
            _ => None,
        },
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
            let (_, lit) = consts.get(&segments[0].name)?;
            let iv = int_consts.get(&segments[0].name).copied();
            Some((lit.clone(), iv))
        }
        _ => None,
    }
}

fn zeroed_hir_expr(ty: &h::Type, span: &HSpan) -> h::Expr {
    match ty {
        h::Type::Struct(sname) => h::Expr::StructInit {
            struct_name: sname.clone(),
            fields: Vec::new(),
            span: span.clone(),
        },
        h::Type::Array { elem, len } => {
            let zero_elem = zeroed_hir_expr(elem, span);
            h::Expr::ArrayLit {
                elems: vec![zero_elem; *len],
                span: span.clone(),
            }
        }
        h::Type::Bool => h::Expr::Lit {
            lit: h::Literal::Bool(false),
            span: span.clone(),
        },
        h::Type::I32 => h::Expr::Lit {
            lit: h::Literal::I32(0),
            span: span.clone(),
        },
        h::Type::I64 => h::Expr::Lit {
            lit: h::Literal::I64(0),
            span: span.clone(),
        },
        h::Type::Usize => h::Expr::Lit {
            lit: h::Literal::Usize(0),
            span: span.clone(),
        },
        h::Type::I8
        | h::Type::I16
        | h::Type::Isize
        | h::Type::U8
        | h::Type::U16
        | h::Type::U32
        | h::Type::U64 => h::Expr::Cast {
            expr: Box::new(h::Expr::Lit {
                lit: h::Literal::I64(0),
                span: span.clone(),
            }),
            ty: ty.clone(),
            span: span.clone(),
        },
        h::Type::F32 => h::Expr::Lit {
            lit: h::Literal::f32(0.0),
            span: span.clone(),
        },
        h::Type::F64 => h::Expr::Lit {
            lit: h::Literal::f64(0.0),
            span: span.clone(),
        },
        h::Type::Str => h::Expr::Lit {
            lit: h::Literal::Str(String::new()),
            span: span.clone(),
        },
        _ => h::Expr::Lit {
            lit: h::Literal::Unit,
            span: span.clone(),
        },
    }
}

fn int_to_hir_lit(v: i128, ty: &h::Type) -> h::Literal {
    match ty {
        h::Type::I64 => h::Literal::I64(v as i64),
        h::Type::Usize => h::Literal::Usize(v as usize),
        h::Type::I32 => h::Literal::I32(v as i32),
        _ => {
            if let Ok(v32) = i32::try_from(v) {
                h::Literal::I32(v32)
            } else {
                h::Literal::I64(v as i64)
            }
        }
    }
}

fn int_lit_fits_type(v: i128, ty: &h::Type) -> bool {
    match ty {
        h::Type::I8 => (i8::MIN as i128..=i8::MAX as i128).contains(&v),
        h::Type::I16 => (i16::MIN as i128..=i16::MAX as i128).contains(&v),
        h::Type::I32 => (i32::MIN as i128..=i32::MAX as i128).contains(&v),
        h::Type::I64 | h::Type::Isize => (i64::MIN as i128..=i64::MAX as i128).contains(&v),
        h::Type::U8 => (0..=u8::MAX as i128).contains(&v),
        h::Type::U16 => (0..=u16::MAX as i128).contains(&v),
        h::Type::U32 => (0..=u32::MAX as i128).contains(&v),
        h::Type::U64 | h::Type::Usize => (0..=u64::MAX as i128).contains(&v),
        _ => false,
    }
}

fn lower_int_lit_with_hint(v: i128, hint: Option<&h::Type>, span: HSpan) -> h::Expr {
    if let Some(ty) = hint
        && ty.is_int()
    {
        if int_lit_fits_type(v, ty) {
            return match ty {
                h::Type::I64 => h::Expr::Lit {
                    lit: h::Literal::I64(v as i64),
                    span,
                },
                h::Type::Usize => h::Expr::Lit {
                    lit: h::Literal::Usize(v as usize),
                    span,
                },
                h::Type::I32 => h::Expr::Lit {
                    lit: h::Literal::I32(v as i32),
                    span,
                },
                _ => h::Expr::Cast {
                    expr: Box::new(h::Expr::Lit {
                        lit: h::Literal::I64(v as i64),
                        span: span.clone(),
                    }),
                    ty: ty.clone(),
                    span,
                },
            };
        }
        // Out-of-range integer literal: keep a wider/mismatched type so fermix-check emits E1006.
        if matches!(ty, h::Type::I64) {
            return h::Expr::Cast {
                expr: Box::new(h::Expr::Lit {
                    lit: h::Literal::I64(v as i64),
                    span: span.clone(),
                }),
                ty: h::Type::U64,
                span,
            };
        }
        return h::Expr::Lit {
            lit: h::Literal::I64(v as i64),
            span,
        };
    }
    let hlit = if let Ok(v32) = i32::try_from(v) {
        h::Literal::I32(v32)
    } else {
        h::Literal::I64(v as i64)
    };
    h::Expr::Lit { lit: hlit, span }
}

pub fn parse_int_lit(raw: &str) -> Option<i128> {
    let clean: String = raw.chars().filter(|&c| c != '_').collect();
    let (radix, digits) = if let Some(rest) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        (16, rest)
    } else if let Some(rest) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        (2, rest)
    } else if let Some(rest) = clean
        .strip_prefix("0o")
        .or_else(|| clean.strip_prefix("0O"))
    {
        (8, rest)
    } else {
        (10, clean.as_str())
    };
    i128::from_str_radix(digits, radix).ok()
}

impl<'a> HirCtx<'a> {
    fn lower_ty(&self, ty: &a::TypeExpr) -> h::Type {
        lower_type_with_consts(
            ty,
            &self.enum_names,
            &self.interface_names,
            &self.int_consts,
        )
    }

    fn lower_fn(&mut self, f: &a::FnDecl, abi: h::FnAbi) -> h::FnDef {
        self.locals.clear();
        let params: Vec<h::Param> = f
            .params
            .iter()
            .map(|p| {
                let ty = self.lower_ty(&p.ty);
                self.locals.insert(p.name.name.clone(), ty.clone());
                h::Param {
                    name: p.name.name.clone(),
                    mode: lower_param_mode(p.mode),
                    ty,
                    span: map_span(self.source, p.span),
                }
            })
            .collect();

        let ok_ty = f
            .ret_type
            .as_ref()
            .map(|t| self.lower_ty(t))
            .unwrap_or(h::Type::Unit);
        let err_ty = f.error_type.as_ref().map(|t| self.lower_ty(t));
        let ret_ty = match &err_ty {
            Some(e) => h::Type::Fallible {
                ok: Box::new(ok_ty.clone()),
                err: Box::new(e.clone()),
            },
            None => ok_ty.clone(),
        };
        self.cur_ok_ty = ok_ty;
        self.cur_err_ty = err_ty;

        let using = f
            .using_clause
            .iter()
            .map(|cap| {
                let cap_name = cap
                    .name
                    .as_ref()
                    .map(|id| id.name.as_str())
                    .unwrap_or_else(|| match &cap.ty.kind {
                        a::TypeKind::Path(p) => {
                            p.segments.last().map(|s| s.name.as_str()).unwrap_or("cap")
                        }
                        _ => "cap",
                    });
                match cap_name.to_ascii_lowercase().as_str() {
                    "alloc" | "allocator" => h::Capability::Alloc,
                    "io" | "ioring" => h::Capability::Io,
                    "ffi" => h::Capability::Ffi,
                    "mem" => h::Capability::Mem,
                    "asm" => h::Capability::Asm,
                    "spawn" => h::Capability::Spawn,
                    other => h::Capability::Custom(other.to_string()),
                }
            })
            .collect();

        let where_clauses = f
            .where_clause
            .iter()
            .filter_map(|wp| lower_where_predicate(self.source, wp))
            .collect();

        let body = f.body.as_ref().map(|blk| self.lower_block(blk));

        h::FnDef {
            name: f.name.name.clone(),
            abi,
            params,
            ret_ty,
            using,
            where_clauses,
            body,
            span: map_span(self.source, f.span),
        }
    }

    fn lower_return_value(&mut self, expr: &a::Expr) -> h::Expr {
        let span = map_span(self.source, expr.span);
        if let a::ExprKind::Fail { error } = &expr.kind {
            let err_hint = self.cur_err_ty.clone();
            return h::Expr::ErrVal {
                ok_ty: self.cur_ok_ty.clone(),
                expr: Box::new(self.lower_expr(error, err_hint.as_ref())),
                span,
            };
        }
        let ok_hint = self.cur_ok_ty.clone();
        if let Some(err_ty) = self.cur_err_ty.clone() {
            if matches!(self.peek_expr_type(expr), Some(h::Type::Fallible { .. })) {
                return self.lower_expr(expr, None);
            }
            let inner = self.lower_expr(expr, Some(&ok_hint));
            h::Expr::OkVal {
                expr: Box::new(inner),
                err_ty,
                span,
            }
        } else {
            self.lower_expr(expr, Some(&ok_hint))
        }
    }

    fn lower_block(&mut self, blk: &a::Block) -> Vec<h::Stmt> {
        let mut out = Vec::new();
        for stmt in &blk.stmts {
            self.lower_stmt(stmt, &mut out);
        }
        if let Some(tail) = &blk.tail {
            fn is_stmt_like_expr(expr: &a::Expr) -> bool {
                match &expr.kind {
                    a::ExprKind::Yield { .. }
                    | a::ExprKind::While { .. }
                    | a::ExprKind::Loop { .. }
                    | a::ExprKind::For { .. }
                    | a::ExprKind::Return { .. }
                    | a::ExprKind::Break { .. }
                    | a::ExprKind::Continue
                    | a::ExprKind::Fail { .. }
                    | a::ExprKind::Assign { .. } => true,
                    a::ExprKind::If {
                        then_branch,
                        else_branch,
                        ..
                    } => {
                        let then_stmt = then_branch.tail.as_deref().is_none_or(is_stmt_like_expr);
                        let else_stmt = else_branch.as_deref().is_none_or(is_stmt_like_expr);
                        then_stmt && else_stmt
                    }
                    a::ExprKind::Block(b) => b.tail.as_deref().is_none_or(is_stmt_like_expr),
                    a::ExprKind::Raw { body, .. } => {
                        body.tail.as_deref().is_none_or(is_stmt_like_expr)
                    }
                    _ => false,
                }
            }
            let is_stmt_tail = is_stmt_like_expr(tail);
            if is_stmt_tail {
                let wrapped = a::Stmt::new(
                    a::StmtKind::Expr {
                        expr: (**tail).clone(),
                        has_semi: true,
                    },
                    tail.span,
                );
                self.lower_stmt(&wrapped, &mut out);
            } else {
                let val = self.lower_return_value(tail);
                out.push(h::Stmt::Return {
                    value: Some(val),
                    span: map_span(self.source, tail.span),
                });
            }
        }
        out
    }

    fn lower_stmt(&mut self, stmt: &a::Stmt, out: &mut Vec<h::Stmt>) {
        match &stmt.kind {
            a::StmtKind::Let { pattern, ty, value } => {
                let name = match &pattern.kind {
                    a::PatternKind::Ident(id) => id.name.clone(),
                    a::PatternKind::Wildcard => "_".to_string(),
                    _ => "_pat".to_string(),
                };
                let hty = ty.as_ref().map(|t| self.lower_ty(t));
                let inferred = hty.clone().or_else(|| self.peek_expr_type(value));
                if let Some(t) = &inferred {
                    self.locals.insert(name.clone(), t.clone());
                }
                let lowered_val = self.lower_expr(value, hty.as_ref());
                out.push(h::Stmt::Let {
                    name,
                    mutable: false,
                    ty: hty,
                    value: lowered_val,
                    span: map_span(self.source, stmt.span),
                });
            }
            a::StmtKind::Var { name, ty, value } => {
                let hty = ty.as_ref().map(|t| self.lower_ty(t));
                let inferred = hty.clone().or_else(|| self.peek_expr_type(value));
                if let Some(t) = &inferred {
                    self.locals.insert(name.name.clone(), t.clone());
                }
                let lowered_val = self.lower_expr(value, hty.as_ref());
                out.push(h::Stmt::Let {
                    name: name.name.clone(),
                    mutable: true,
                    ty: hty,
                    value: lowered_val,
                    span: map_span(self.source, stmt.span),
                });
            }
            a::StmtKind::Expr { expr, .. } => match &expr.kind {
                a::ExprKind::Return { value } => {
                    let hval = value.as_ref().map(|e| self.lower_return_value(e));
                    out.push(h::Stmt::Return {
                        value: hval,
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::Break { .. } => {
                    out.push(h::Stmt::Break {
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::Continue => {
                    out.push(h::Stmt::Continue {
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::Yield { is_inout, value } => {
                    let expected = self.cur_ok_ty.clone();
                    let hval = self.lower_expr(value, Some(&expected));
                    out.push(h::Stmt::Yield {
                        is_inout: *is_inout,
                        value: hval,
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::Fail { .. } => {
                    let hval = self.lower_return_value(expr);
                    out.push(h::Stmt::Return {
                        value: Some(hval),
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::Assign { op, target, value } => {
                    if let a::ExprKind::Index { receiver, index } = &target.kind {
                        let elem_ty = self.peek_expr_type(target);
                        let h_recv = self.lower_expr(receiver, None);
                        let h_idx = self.lower_expr(index, Some(&h::Type::I64));
                        let rhs = self.lower_expr(value, elem_ty.as_ref());
                        let final_val = match op {
                            a::AssignOp::Assign => rhs,
                            a::AssignOp::AddAssign => h::Expr::Binary {
                                op: h::BinOp::Add,
                                lhs: Box::new(h::Expr::Index {
                                    target: Box::new(h_recv.clone()),
                                    index: Box::new(h_idx.clone()),
                                    span: map_span(self.source, target.span),
                                }),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::SubAssign => h::Expr::Binary {
                                op: h::BinOp::Sub,
                                lhs: Box::new(h::Expr::Index {
                                    target: Box::new(h_recv.clone()),
                                    index: Box::new(h_idx.clone()),
                                    span: map_span(self.source, target.span),
                                }),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            _ => rhs,
                        };
                        out.push(h::Stmt::IndexAssign {
                            target: h_recv,
                            index: h_idx,
                            value: final_val,
                            span: map_span(self.source, expr.span),
                        });
                    } else if let Some(place) = lower_place(self.source, target) {
                        let target_ty = self.infer_place_type(&place);
                        let rhs = self.lower_expr(value, target_ty.as_ref());
                        let final_val = match op {
                            a::AssignOp::Assign => rhs,
                            a::AssignOp::AddAssign => h::Expr::Binary {
                                op: h::BinOp::Add,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::SubAssign => h::Expr::Binary {
                                op: h::BinOp::Sub,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::MulAssign => h::Expr::Binary {
                                op: h::BinOp::Mul,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::DivAssign => h::Expr::Binary {
                                op: h::BinOp::Div,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::BitAndAssign => h::Expr::Binary {
                                op: h::BinOp::BitAnd,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::BitOrAssign => h::Expr::Binary {
                                op: h::BinOp::BitOr,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::BitXorAssign => h::Expr::Binary {
                                op: h::BinOp::BitXor,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::ShlAssign => h::Expr::Binary {
                                op: h::BinOp::Shl,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            a::AssignOp::ShrAssign => h::Expr::Binary {
                                op: h::BinOp::Shr,
                                lhs: Box::new(h::Expr::Place(place.clone())),
                                rhs: Box::new(rhs),
                                span: map_span(self.source, expr.span),
                            },
                            _ => rhs,
                        };
                        out.push(h::Stmt::Assign {
                            place,
                            value: final_val,
                            span: map_span(self.source, expr.span),
                        });
                    } else if matches!(target.kind, a::ExprKind::Call { .. }) {
                        let rhs_hint = match self.peek_expr_type(target) {
                            Some(h::Type::BorrowedRef { inner, .. }) => Some(*inner),
                            other => other,
                        };
                        out.push(h::Stmt::Expr {
                            expr: self.lower_expr(target, None),
                            span: map_span(self.source, target.span),
                        });
                        out.push(h::Stmt::Expr {
                            expr: self.lower_expr(value, rhs_hint.as_ref()),
                            span: map_span(self.source, value.span),
                        });
                    }
                }
                a::ExprKind::If {
                    cond,
                    then_branch,
                    else_branch,
                    ..
                } => {
                    let else_stmts = match else_branch {
                        Some(eb) => match &eb.kind {
                            a::ExprKind::Block(b) => self.lower_block(b),
                            _ => {
                                let mut v = Vec::new();
                                self.lower_stmt(
                                    &a::Stmt::new(
                                        a::StmtKind::Expr {
                                            expr: (**eb).clone(),
                                            has_semi: true,
                                        },
                                        eb.span,
                                    ),
                                    &mut v,
                                );
                                v
                            }
                        },
                        None => Vec::new(),
                    };
                    out.push(h::Stmt::If {
                        cond: self.lower_expr(cond, Some(&h::Type::Bool)),
                        then_branch: self.lower_block(then_branch),
                        else_branch: else_stmts,
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::While { cond, body } => {
                    out.push(h::Stmt::While {
                        cond: self.lower_expr(cond, Some(&h::Type::Bool)),
                        body: self.lower_block(body),
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::Loop { max_iters, body } => {
                    out.push(h::Stmt::BoundedLoop {
                        max_iters: max_iters
                            .as_deref()
                            .map(|m| self.lower_expr(m, Some(&h::Type::I64))),
                        body: self.lower_block(body),
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::For {
                    binding,
                    iter,
                    body,
                    ..
                } => {
                    if let a::PatternKind::Ident(var_id) = &binding.kind
                        && let a::ExprKind::Range {
                            start: Some(s),
                            end: Some(e),
                            ..
                        } = &iter.kind
                    {
                        let bound_ty = match (self.peek_expr_type(s), self.peek_expr_type(e)) {
                            (Some(t), _) if t.is_int() => t,
                            (_, Some(t)) if t.is_int() => t,
                            _ => h::Type::I64,
                        };
                        self.locals.insert(var_id.name.clone(), bound_ty.clone());
                        out.push(h::Stmt::ForRange {
                            var: var_id.name.clone(),
                            start: self.lower_expr(s, Some(&bound_ty)),
                            end: self.lower_expr(e, Some(&bound_ty)),
                            body: self.lower_block(body),
                            span: map_span(self.source, expr.span),
                        });
                    }
                }
                a::ExprKind::Raw { caps, body } => {
                    out.push(h::Stmt::RawBlock {
                        caps: caps.iter().map(|c| c.name.clone()).collect(),
                        body: self.lower_block(body),
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::BuiltinCall { name, args, .. } if name.name == "parallel" => {
                    let mut branches = Vec::with_capacity(args.len());
                    for arg in args {
                        match &arg.expr.kind {
                            a::ExprKind::Block(block) => {
                                branches.push(self.lower_block(block));
                            }
                            _ => {
                                let mut branch_stmts = Vec::new();
                                self.lower_stmt(
                                    &a::Stmt::new(
                                        a::StmtKind::Expr {
                                            expr: arg.expr.clone(),
                                            has_semi: true,
                                        },
                                        arg.span,
                                    ),
                                    &mut branch_stmts,
                                );
                                branches.push(branch_stmts);
                            }
                        }
                    }
                    out.push(h::Stmt::Parallel {
                        branches,
                        span: map_span(self.source, expr.span),
                    });
                }
                a::ExprKind::BuiltinCall { name, args, .. } if name.name == "print" => {
                    if let Some(val_arg) = args.get(1) {
                        out.push(h::Stmt::Expr {
                            expr: self.lower_expr(&val_arg.expr, None),
                            span: map_span(self.source, val_arg.span),
                        });
                    }
                }
                _ => {
                    out.push(h::Stmt::Expr {
                        expr: self.lower_expr(expr, None),
                        span: map_span(self.source, expr.span),
                    });
                }
            },
            a::StmtKind::Empty | a::StmtKind::Defer { .. } | a::StmtKind::Item(_) => {}
        }
    }

    fn infer_place_type(&self, place: &h::Place) -> Option<h::Type> {
        let mut ty = self.locals.get(&place.root)?.clone();
        for f in &place.fields {
            if let h::Type::Struct(sname) = &ty {
                ty = self.struct_fields.get(sname)?.get(f)?.clone();
            } else {
                return None;
            }
        }
        Some(ty)
    }

    fn peek_expr_type(&self, expr: &a::Expr) -> Option<h::Type> {
        match &expr.kind {
            a::ExprKind::Path { segments, .. } => {
                if segments.len() == 2 && self.enum_names.contains(&segments[0].name) {
                    return Some(h::Type::Enum(segments[0].name.clone()));
                }
                if segments.len() == 1
                    && !self.locals.contains_key(&segments[0].name)
                    && let Some((cty, _)) = self.consts.get(&segments[0].name)
                {
                    return Some(cty.clone());
                }
                let p = lower_place(self.source, expr)?;
                self.infer_place_type(&p)
            }
            a::ExprKind::Field { receiver, field } => {
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && self.enum_names.contains(&segments[0].name)
                {
                    return Some(h::Type::Enum(segments[0].name.clone()));
                }
                if field.name == "len"
                    && matches!(
                        self.peek_expr_type(receiver),
                        Some(h::Type::Slice(_) | h::Type::Array { .. })
                    )
                {
                    return Some(h::Type::Usize);
                }
                if let Some(p) = lower_place(self.source, expr) {
                    return self.infer_place_type(&p);
                }
                if let Some(h::Type::Struct(sname)) = self.peek_expr_type(receiver) {
                    return self
                        .struct_fields
                        .get(&sname)
                        .and_then(|fs| fs.get(&field.name))
                        .cloned();
                }
                None
            }
            a::ExprKind::StructLit { path, .. } => {
                let sname = path.last()?.name.clone();
                if self.enum_names.contains(&sname) {
                    Some(h::Type::Enum(sname))
                } else {
                    Some(h::Type::Struct(sname))
                }
            }
            a::ExprKind::Call { callee, .. } => match &callee.kind {
                a::ExprKind::Path { segments, .. } => {
                    if segments.len() == 2 && self.enum_names.contains(&segments[0].name) {
                        return Some(h::Type::Enum(segments[0].name.clone()));
                    }
                    let fname = &segments.last()?.name;
                    self.fn_ret_types.get(fname).cloned()
                }
                _ => None,
            },
            a::ExprKind::MethodCall {
                receiver, method, ..
            } => {
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && self.enum_names.contains(&segments[0].name)
                {
                    return Some(h::Type::Enum(segments[0].name.clone()));
                }
                let rty = self.peek_expr_type(receiver)?;
                match rty {
                    h::Type::Interface(iname) => self
                        .interface_methods
                        .get(&(iname, method.name.clone()))
                        .map(|(_, r)| r.clone()),
                    h::Type::Struct(sname) | h::Type::Enum(sname) => self
                        .impl_methods
                        .get(&(sname, method.name.clone()))
                        .map(|(_, r)| r.clone()),
                    _ => None,
                }
            }
            a::ExprKind::Try { expr: inner } => match self.peek_expr_type(inner)? {
                h::Type::Fallible { ok, .. } => Some(*ok),
                other => Some(other),
            },
            a::ExprKind::Catch { expr: inner, .. } => match self.peek_expr_type(inner)? {
                h::Type::Fallible { ok, .. } => Some(*ok),
                other => Some(other),
            },
            a::ExprKind::Index { receiver, .. } => match self.peek_expr_type(receiver)? {
                h::Type::Array { elem, .. } | h::Type::Slice(elem) => Some(*elem),
                _ => None,
            },
            a::ExprKind::ArrayLit(elems) => {
                let elem_ty = elems
                    .first()
                    .and_then(|e| self.peek_expr_type(e))
                    .unwrap_or(h::Type::I64);
                Some(h::Type::Array {
                    elem: Box::new(elem_ty),
                    len: elems.len(),
                })
            }
            a::ExprKind::ArrayRepeat { value, count } => {
                let elem_ty = self.peek_expr_type(value).unwrap_or(h::Type::I64);
                let len = eval_const_usize_with_consts(count, &self.int_consts).unwrap_or(0);
                Some(h::Type::Array {
                    elem: Box::new(elem_ty),
                    len,
                })
            }
            a::ExprKind::Cast { ty, .. } => Some(self.lower_ty(ty)),
            a::ExprKind::Raw { body, .. } => {
                body.tail.as_deref().and_then(|t| self.peek_expr_type(t))
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } => match name.name.as_str() {
                "ptr_of" => args
                    .first()
                    .and_then(|a| self.peek_expr_type(&a.expr))
                    .map(|inner| h::Type::RawPtr {
                        mutable: false,
                        inner: Box::new(inner),
                    }),
                "ptr_mut" => args
                    .first()
                    .and_then(|a| self.peek_expr_type(&a.expr))
                    .map(|inner| h::Type::RawPtr {
                        mutable: true,
                        inner: Box::new(inner),
                    }),
                "int_to_ptr" => type_args.first().and_then(|ta| match ta {
                    a::TypeArg::Type(t) => {
                        let ty = self.lower_ty(t);
                        Some(match ty {
                            h::Type::RawPtr { .. } => ty,
                            other => h::Type::RawPtr {
                                mutable: false,
                                inner: Box::new(other),
                            },
                        })
                    }
                    _ => None,
                }),
                "ptr_to_int" => Some(h::Type::Usize),
                "volatile_read" => type_args.first().and_then(|ta| match ta {
                    a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                    _ => None,
                }),
                "volatile_write" => Some(h::Type::Unit),
                "sat_add" | "sat_sub" | "sat_mul" | "sat_clamp" | "wrap_add" | "wrap_sub"
                | "wrap_mul" => type_args.first().and_then(|ta| match ta {
                    a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                    _ => None,
                }),
                "checked_add" | "checked_sub" | "checked_mul" | "checked_div" => {
                    Some(h::Type::Bool)
                }
                "bf_get" | "bf_set" => type_args.first().and_then(|ta| match ta {
                    a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                    _ => None,
                }),
                "mmio" => Some(h::Type::Usize),
                "mmio_read" => type_args.first().and_then(|ta| match ta {
                    a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                    _ => None,
                }),
                "mmio_write" => Some(h::Type::Unit),
                _ => None,
            },
            a::ExprKind::Unary { expr: inner, .. } => self.peek_expr_type(inner),
            a::ExprKind::Binary { lhs, rhs, .. } => self
                .peek_expr_type(lhs)
                .or_else(|| self.peek_expr_type(rhs)),
            a::ExprKind::If {
                then_branch,
                else_branch,
                ..
            } => then_branch
                .tail
                .as_deref()
                .and_then(|t| self.peek_expr_type(t))
                .or_else(|| else_branch.as_deref().and_then(|e| self.peek_expr_type(e))),
            a::ExprKind::Block(blk) => blk.tail.as_deref().and_then(|t| self.peek_expr_type(t)),
            _ => None,
        }
    }

    fn maybe_coerce_to_interface(
        &mut self,
        expr: &a::Expr,
        lowered: h::Expr,
        hint: Option<&h::Type>,
    ) -> h::Expr {
        if let Some(h::Type::Interface(iface_name)) = hint
            && let Some(actual_ty) = self.peek_expr_type(expr)
        {
            let conc_name = match actual_ty {
                h::Type::Struct(s) | h::Type::Enum(s) => Some(s),
                _ => None,
            };
            if let Some(conc) = conc_name
                && self
                    .impl_pairs
                    .contains(&(iface_name.clone(), conc.clone()))
            {
                let span = lowered.span().clone();
                return h::Expr::Call {
                    callee: format!("__fermix_coerce_{iface_name}_{conc}"),
                    args: vec![h::Arg {
                        mode: h::ArgMode::Let,
                        expr: lowered,
                        span: span.clone(),
                    }],
                    span,
                };
            }
        }
        lowered
    }

    fn lower_expr(&mut self, expr: &a::Expr, hint: Option<&h::Type>) -> h::Expr {
        let span = map_span(self.source, expr.span);
        let lowered = match &expr.kind {
            a::ExprKind::Literal(lit) => {
                if let a::Literal::Int(s) = lit {
                    let v = parse_int_lit(s).unwrap_or(0);
                    return lower_int_lit_with_hint(v, hint, span);
                }
                let hlit = match lit {
                    a::Literal::Bool(b) => h::Literal::Bool(*b),
                    a::Literal::Int(_) => unreachable!(),
                    a::Literal::String(s) => h::Literal::Str(s.clone()),
                    a::Literal::Char(c) => h::Literal::I32(*c as i32),
                    a::Literal::Float(raw) => {
                        let clean = raw.replace('_', "");
                        match hint {
                            Some(h::Type::F32) => {
                                h::Literal::f32(clean.parse::<f32>().unwrap_or(0.0))
                            }
                            _ => h::Literal::f64(clean.parse::<f64>().unwrap_or(0.0)),
                        }
                    }
                };
                h::Expr::Lit { lit: hlit, span }
            }
            a::ExprKind::Path { segments, .. } => {
                if segments.len() == 2 && self.enum_names.contains(&segments[0].name) {
                    return h::Expr::EnumConstruct {
                        enum_name: segments[0].name.clone(),
                        variant: segments[1].name.clone(),
                        payload: Vec::new(),
                        span,
                    };
                }
                if segments.len() == 1
                    && !self.locals.contains_key(&segments[0].name)
                    && let Some((cty, lit)) = self.consts.get(&segments[0].name)
                {
                    let lit_expr = h::Expr::Lit {
                        lit: lit.clone(),
                        span: span.clone(),
                    };
                    if matches!(
                        cty,
                        h::Type::I8
                            | h::Type::I16
                            | h::Type::Isize
                            | h::Type::U8
                            | h::Type::U16
                            | h::Type::U32
                            | h::Type::U64
                    ) {
                        return h::Expr::Cast {
                            expr: Box::new(lit_expr),
                            ty: cty.clone(),
                            span,
                        };
                    }
                    return lit_expr;
                }
                if let Some(p) = lower_place(self.source, expr) {
                    let place_expr = h::Expr::Place(p.clone());
                    if let Some(h::Type::Slice(_)) = hint
                        && p.fields.is_empty()
                        && let Some(h::Type::Array { len, .. }) = self.locals.get(&p.root).cloned()
                    {
                        let count = len.min(64);
                        let elems = (0..count)
                            .map(|i| h::Expr::Index {
                                target: Box::new(place_expr.clone()),
                                index: Box::new(h::Expr::Lit {
                                    lit: h::Literal::I64(i as i64),
                                    span: span.clone(),
                                }),
                                span: span.clone(),
                            })
                            .collect();
                        return h::Expr::ArrayLit { elems, span };
                    }
                    place_expr
                } else {
                    h::Expr::Lit {
                        lit: h::Literal::Unit,
                        span,
                    }
                }
            }
            a::ExprKind::Field { receiver, field } => {
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && self.enum_names.contains(&segments[0].name)
                {
                    return h::Expr::EnumConstruct {
                        enum_name: segments[0].name.clone(),
                        variant: field.name.clone(),
                        payload: Vec::new(),
                        span,
                    };
                }
                if field.name == "len"
                    && matches!(
                        self.peek_expr_type(receiver),
                        Some(h::Type::Slice(_) | h::Type::Array { .. })
                    )
                {
                    return h::Expr::SliceLen {
                        target: Box::new(self.lower_expr(receiver, None)),
                        span,
                    };
                }
                if let Some(p) = lower_place(self.source, expr) {
                    h::Expr::Place(p)
                } else {
                    let tmp_name = format!("__field_recv_{}", span.line * 10000 + span.col);
                    let recv_expr = self.lower_expr(receiver, None);
                    let place = h::Place {
                        root: tmp_name.clone(),
                        fields: vec![field.name.clone()],
                        span: span.clone(),
                    };
                    h::Expr::Block {
                        stmts: vec![h::Stmt::Let {
                            name: tmp_name,
                            mutable: false,
                            ty: None,
                            value: recv_expr,
                            span: span.clone(),
                        }],
                        tail: Some(Box::new(h::Expr::Place(place))),
                        span,
                    }
                }
            }
            a::ExprKind::Unary { op, expr: inner } => {
                if matches!(op, a::UnaryOp::Neg)
                    && let a::ExprKind::Literal(a::Literal::Int(s)) = &inner.kind
                {
                    let v = -parse_int_lit(s).unwrap_or(0);
                    return lower_int_lit_with_hint(v, hint, span);
                }
                let hop = match op {
                    a::UnaryOp::Neg => h::UnOp::Neg,
                    a::UnaryOp::Not | a::UnaryOp::BitNot => h::UnOp::Not,
                    a::UnaryOp::Deref => return self.lower_expr(inner, hint),
                };
                h::Expr::Unary {
                    op: hop,
                    operand: Box::new(self.lower_expr(inner, hint)),
                    span,
                }
            }
            a::ExprKind::Binary { op, lhs, rhs } => {
                let lhs_peek = self.peek_expr_type(lhs);
                let rhs_peek = self.peek_expr_type(rhs);
                let operand_hint = lhs_peek
                    .as_ref()
                    .or(rhs_peek.as_ref())
                    .or(hint.filter(|t| t.is_int() || t.is_float()));
                let hop = match op {
                    a::BinaryOp::Add => h::BinOp::Add,
                    a::BinaryOp::Sub => h::BinOp::Sub,
                    a::BinaryOp::Mul => h::BinOp::Mul,
                    a::BinaryOp::Div | a::BinaryOp::Rem => h::BinOp::Div,
                    a::BinaryOp::Eq => h::BinOp::Eq,
                    a::BinaryOp::Ne => h::BinOp::Ne,
                    a::BinaryOp::Lt => h::BinOp::Lt,
                    a::BinaryOp::Le => h::BinOp::Le,
                    a::BinaryOp::Gt => h::BinOp::Gt,
                    a::BinaryOp::Ge => h::BinOp::Ge,
                    a::BinaryOp::And => h::BinOp::And,
                    a::BinaryOp::Or => h::BinOp::Or,
                    a::BinaryOp::BitAnd => h::BinOp::BitAnd,
                    a::BinaryOp::BitOr => h::BinOp::BitOr,
                    a::BinaryOp::BitXor => h::BinOp::BitXor,
                    a::BinaryOp::Shl => h::BinOp::Shl,
                    a::BinaryOp::Shr => h::BinOp::Shr,
                };
                h::Expr::Binary {
                    op: hop,
                    lhs: Box::new(self.lower_expr(lhs, operand_hint)),
                    rhs: Box::new(self.lower_expr(rhs, operand_hint)),
                    span,
                }
            }
            a::ExprKind::StructLit { path, fields, .. } => {
                let struct_name = if let Some(last) = path.last() {
                    last.name.clone()
                } else if let Some(h::Type::Struct(name)) = hint {
                    name.clone()
                } else {
                    "Anon".to_string()
                };
                let fmap = self.struct_fields.get(&struct_name).cloned();
                let hfields = fields
                    .iter()
                    .map(|fi| {
                        let fhint = fmap.as_ref().and_then(|m| m.get(&fi.name.name));
                        let val = match &fi.value {
                            Some(v) => self.lower_expr(v, fhint),
                            None => h::Expr::Place(h::Place::var(
                                &fi.name.name,
                                map_span(self.source, fi.name.span),
                            )),
                        };
                        (fi.name.name.clone(), val)
                    })
                    .collect();
                h::Expr::StructInit {
                    struct_name,
                    fields: hfields,
                    span,
                }
            }
            a::ExprKind::Call { callee, args } => {
                if let a::ExprKind::Path { segments, .. } = &callee.kind
                    && segments.len() == 2
                    && self.enum_names.contains(&segments[0].name)
                {
                    let enum_name = segments[0].name.clone();
                    let variant = segments[1].name.clone();
                    let payload_hints = self
                        .enum_variants
                        .get(&enum_name)
                        .and_then(|vm| vm.get(&variant))
                        .cloned();
                    let payload = args
                        .iter()
                        .enumerate()
                        .map(|(idx, arg)| {
                            let phint = payload_hints.as_ref().and_then(|ps| ps.get(idx));
                            self.lower_expr(&arg.expr, phint)
                        })
                        .collect();
                    return h::Expr::EnumConstruct {
                        enum_name,
                        variant,
                        payload,
                        span,
                    };
                }
                let callee_name = match &callee.kind {
                    a::ExprKind::Path { segments, .. } => segments
                        .last()
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| "unknown".to_string()),
                    _ => "unknown".to_string(),
                };
                let param_tys = self.fn_params.get(&callee_name).cloned();
                let hargs = args
                    .iter()
                    .enumerate()
                    .map(|(idx, arg)| {
                        let phint = param_tys.as_ref().and_then(|ps| ps.get(idx));
                        let expr_hint = if arg.mode == a::ArgMode::Inout
                            && matches!(phint, Some(h::Type::Slice(_)))
                        {
                            None
                        } else {
                            phint
                        };
                        h::Arg {
                            mode: match arg.mode {
                                a::ArgMode::Default => h::ArgMode::Let,
                                a::ArgMode::Inout => h::ArgMode::Inout,
                                a::ArgMode::Sink => h::ArgMode::Sink,
                            },
                            expr: self.lower_expr(&arg.expr, expr_hint),
                            span: map_span(self.source, arg.span),
                        }
                    })
                    .collect();
                h::Expr::Call {
                    callee: callee_name,
                    args: hargs,
                    span,
                }
            }
            a::ExprKind::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && self.enum_names.contains(&segments[0].name)
                {
                    let enum_name = segments[0].name.clone();
                    let variant = method.name.clone();
                    let payload_hints = self
                        .enum_variants
                        .get(&enum_name)
                        .and_then(|vm| vm.get(&variant))
                        .cloned();
                    let payload = args
                        .iter()
                        .enumerate()
                        .map(|(idx, arg)| {
                            let phint = payload_hints.as_ref().and_then(|ps| ps.get(idx));
                            self.lower_expr(&arg.expr, phint)
                        })
                        .collect();
                    return h::Expr::EnumConstruct {
                        enum_name,
                        variant,
                        payload,
                        span,
                    };
                }
                let recv_ty = self.peek_expr_type(receiver);
                let stub_callee = match &recv_ty {
                    Some(h::Type::Interface(iname)) => {
                        format!("__fermix_iface_{iname}_{}", method.name)
                    }
                    Some(h::Type::Struct(sname) | h::Type::Enum(sname)) => {
                        format!("__fermix_impl_{sname}_{}", method.name)
                    }
                    _ => method.name.clone(),
                };
                let param_tys = self.fn_params.get(&stub_callee).cloned();
                let mut hargs = Vec::with_capacity(args.len() + 1);
                hargs.push(h::Arg {
                    mode: h::ArgMode::Let,
                    expr: self.lower_expr(receiver, None),
                    span: map_span(self.source, receiver.span),
                });
                for (idx, arg) in args.iter().enumerate() {
                    let phint = param_tys.as_ref().and_then(|ps| ps.get(idx + 1));
                    hargs.push(h::Arg {
                        mode: match arg.mode {
                            a::ArgMode::Default => h::ArgMode::Let,
                            a::ArgMode::Inout => h::ArgMode::Inout,
                            a::ArgMode::Sink => h::ArgMode::Sink,
                        },
                        expr: self.lower_expr(&arg.expr, phint),
                        span: map_span(self.source, arg.span),
                    });
                }
                h::Expr::Call {
                    callee: stub_callee,
                    args: hargs,
                    span,
                }
            }
            a::ExprKind::Match { scrutinee, arms } => {
                let h_scrut = self.lower_expr(scrutinee, None);
                let scrut_enum_name = match self.peek_expr_type(scrutinee) {
                    Some(h::Type::Enum(en)) => Some(en),
                    _ => None,
                };
                let mut harms = Vec::with_capacity(arms.len());
                for arm in arms {
                    let hpat = self.lower_match_pattern(&arm.pattern, scrut_enum_name.as_deref());
                    let saved_locals = self.locals.clone();
                    if let h::MatchPattern::Variant {
                        ref enum_name,
                        ref variant,
                        ref bindings,
                    } = hpat
                    {
                        let en_lookup = enum_name.as_deref().or(scrut_enum_name.as_deref());
                        if let Some(en) = en_lookup
                            && let Some(ptys) =
                                self.enum_variants.get(en).and_then(|vm| vm.get(variant))
                        {
                            for (bname, pty) in bindings.iter().zip(ptys.iter()) {
                                if bname != "_" {
                                    self.locals.insert(bname.clone(), pty.clone());
                                }
                            }
                        }
                    }
                    let hbody = self.lower_expr(&arm.body, hint);
                    self.locals = saved_locals;
                    harms.push(h::MatchArm {
                        pattern: hpat,
                        body: hbody,
                        span: map_span(self.source, arm.span),
                    });
                }
                h::Expr::Match {
                    scrutinee: Box::new(h_scrut),
                    arms: harms,
                    span,
                }
            }
            a::ExprKind::Block(blk) => {
                if blk.stmts.is_empty() {
                    if let Some(tail) = &blk.tail {
                        self.lower_expr(tail, hint)
                    } else {
                        h::Expr::Lit {
                            lit: h::Literal::Unit,
                            span,
                        }
                    }
                } else {
                    let mut stmts = Vec::new();
                    for s in &blk.stmts {
                        self.lower_stmt(s, &mut stmts);
                    }
                    let tail = blk
                        .tail
                        .as_ref()
                        .map(|t| Box::new(self.lower_expr(t, hint)));
                    h::Expr::Block { stmts, tail, span }
                }
            }
            a::ExprKind::Raw { caps, body } => {
                let saved_locals = self.locals.clone();
                let mut raw_stmts = Vec::new();
                for s in &body.stmts {
                    self.lower_stmt(s, &mut raw_stmts);
                }
                let tail = body
                    .tail
                    .as_ref()
                    .map(|t| Box::new(self.lower_expr(t, hint)));
                self.locals = saved_locals;
                h::Expr::RawBlock {
                    caps: caps.iter().map(|c| c.name.clone()).collect(),
                    stmts: raw_stmts,
                    tail,
                    span,
                }
            }
            a::ExprKind::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let h_cond = self.lower_expr(cond, Some(&h::Type::Bool));
                let saved_locals = self.locals.clone();
                let then_span = map_span(self.source, then_branch.span);
                let h_then = if then_branch.stmts.is_empty() {
                    if let Some(tail) = &then_branch.tail {
                        self.lower_expr(tail, hint)
                    } else {
                        h::Expr::Lit {
                            lit: h::Literal::Unit,
                            span: then_span,
                        }
                    }
                } else {
                    let mut stmts = Vec::new();
                    for s in &then_branch.stmts {
                        self.lower_stmt(s, &mut stmts);
                    }
                    let tail = then_branch
                        .tail
                        .as_ref()
                        .map(|t| Box::new(self.lower_expr(t, hint)));
                    h::Expr::Block {
                        stmts,
                        tail,
                        span: then_span,
                    }
                };
                self.locals = saved_locals.clone();
                let h_else = else_branch.as_ref().map(|eb| {
                    let lowered_eb = self.lower_expr(eb, hint);
                    self.locals = saved_locals;
                    Box::new(lowered_eb)
                });
                h::Expr::If {
                    cond: Box::new(h_cond),
                    then_branch: Box::new(h_then),
                    else_branch: h_else,
                    span,
                }
            }
            a::ExprKind::Return { value } => {
                let hval = value.as_ref().map(|e| self.lower_return_value(e));
                h::Expr::Block {
                    stmts: vec![h::Stmt::Return {
                        value: hval,
                        span: span.clone(),
                    }],
                    tail: None,
                    span,
                }
            }
            a::ExprKind::Try { expr: inner } => h::Expr::Try {
                expr: Box::new(self.lower_expr(inner, None)),
                span,
            },
            a::ExprKind::Catch {
                expr: inner,
                err_binding,
                handler,
            } => {
                let inner_ty = self.peek_expr_type(inner);
                let (ok_hint, err_ty) = match inner_ty {
                    Some(h::Type::Fallible { ok, err }) => (Some(*ok), Some(*err)),
                    _ => (hint.cloned(), None),
                };
                let h_inner = self.lower_expr(inner, None);
                let eb_name = err_binding
                    .as_ref()
                    .map(|id| id.name.clone())
                    .unwrap_or_else(|| "_err".to_string());
                let saved_locals = self.locals.clone();
                if let Some(ety) = err_ty {
                    self.locals.insert(eb_name.clone(), ety);
                }
                let h_fallback = self.lower_expr(handler, ok_hint.as_ref().or(hint));
                self.locals = saved_locals;
                h::Expr::Catch {
                    expr: Box::new(h_inner),
                    err_binding: eb_name,
                    fallback: Box::new(h_fallback),
                    span,
                }
            }
            a::ExprKind::Fail { error } => {
                let err_hint = self.cur_err_ty.clone();
                h::Expr::ErrVal {
                    ok_ty: self.cur_ok_ty.clone(),
                    expr: Box::new(self.lower_expr(error, err_hint.as_ref())),
                    span,
                }
            }
            a::ExprKind::Index { receiver, index } => h::Expr::Index {
                target: Box::new(self.lower_expr(receiver, None)),
                index: Box::new(self.lower_expr(index, Some(&h::Type::I64))),
                span,
            },
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if matches!(
                name.name.as_str(),
                "ptr_of"
                    | "ptr_mut"
                    | "int_to_ptr"
                    | "ptr_to_int"
                    | "volatile_read"
                    | "volatile_write"
            ) =>
            {
                let unit_expr = || h::Expr::Lit {
                    lit: h::Literal::Unit,
                    span: span.clone(),
                };
                let first_type_arg = || {
                    type_args
                        .first()
                        .and_then(|ta| match ta {
                            a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                            _ => None,
                        })
                        .unwrap_or(h::Type::Unit)
                };
                let kind = match name.name.as_str() {
                    "ptr_of" => {
                        let inner = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, None))
                            .unwrap_or_else(unit_expr);
                        h::MemIntrinsicKind::PtrOf {
                            expr: Box::new(inner),
                        }
                    }
                    "ptr_mut" => {
                        let (is_inout, inner) = args
                            .first()
                            .map(|a| {
                                (
                                    matches!(a.mode, a::ArgMode::Inout),
                                    self.lower_expr(&a.expr, None),
                                )
                            })
                            .unwrap_or_else(|| (false, unit_expr()));
                        h::MemIntrinsicKind::PtrMut {
                            expr: Box::new(inner),
                            is_inout,
                        }
                    }
                    "int_to_ptr" => {
                        let target_ty = first_type_arg();
                        let addr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, Some(&h::Type::Usize)))
                            .unwrap_or_else(unit_expr);
                        h::MemIntrinsicKind::IntToPtr {
                            target_ty,
                            addr: Box::new(addr),
                        }
                    }
                    "ptr_to_int" => {
                        let ptr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, None))
                            .unwrap_or_else(unit_expr);
                        h::MemIntrinsicKind::PtrToInt { ptr: Box::new(ptr) }
                    }
                    "volatile_read" => {
                        let val_ty = first_type_arg();
                        let ptr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, None))
                            .unwrap_or_else(unit_expr);
                        h::MemIntrinsicKind::VolatileRead {
                            val_ty,
                            ptr: Box::new(ptr),
                        }
                    }
                    "volatile_write" => {
                        let val_ty = first_type_arg();
                        let ptr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, None))
                            .unwrap_or_else(unit_expr);
                        let value = args
                            .get(1)
                            .map(|a| self.lower_expr(&a.expr, Some(&val_ty)))
                            .unwrap_or_else(unit_expr);
                        h::MemIntrinsicKind::VolatileWrite {
                            val_ty,
                            ptr: Box::new(ptr),
                            value: Box::new(value),
                        }
                    }
                    _ => unreachable!(),
                };
                h::Expr::MemIntrinsic { kind, span }
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if parse_hir_arith_intrinsic(&name.name).is_some() => {
                let kind = parse_hir_arith_intrinsic(&name.name).unwrap();
                let int_ty = type_args
                    .first()
                    .and_then(|ta| match ta {
                        a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                        _ => None,
                    })
                    .unwrap_or(h::Type::Unit);
                let out_is_inout = kind.is_checked()
                    && args
                        .get(2)
                        .is_some_and(|a| matches!(a.mode, a::ArgMode::Inout));
                let lowered_args = args
                    .iter()
                    .map(|a| self.lower_expr(&a.expr, Some(&int_ty)))
                    .collect();
                h::Expr::ArithIntrinsic {
                    kind,
                    int_ty,
                    args: lowered_args,
                    out_is_inout,
                    span,
                }
            }
            a::ExprKind::BuiltinCall { name, args, .. }
                if name.name.starts_with("saturating_") || name.name.starts_with("wrapping_") =>
            {
                let lowered_args = args
                    .iter()
                    .map(|a| h::Arg {
                        mode: match a.mode {
                            a::ArgMode::Default => h::ArgMode::Let,
                            a::ArgMode::Inout => h::ArgMode::Inout,
                            a::ArgMode::Sink => h::ArgMode::Sink,
                        },
                        expr: self.lower_expr(&a.expr, None),
                        span: map_span(self.source, a.span),
                    })
                    .collect();
                h::Expr::Call {
                    callee: format!("@{}", name.name),
                    args: lowered_args,
                    span,
                }
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if matches!(name.name.as_str(), "bf_get" | "bf_set") => {
                let kind = if name.name == "bf_get" {
                    h::BitfieldIntrinsicKind::Get
                } else {
                    h::BitfieldIntrinsicKind::Set
                };
                let int_ty = type_args
                    .first()
                    .and_then(|ta| match ta {
                        a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                        _ => None,
                    })
                    .unwrap_or(h::Type::Unit);
                let mut lowered_args = Vec::with_capacity(args.len());
                for (idx, arg) in args.iter().enumerate() {
                    let arg_hint = if idx == 0 || idx == 3 {
                        Some(&int_ty)
                    } else {
                        Some(&h::Type::U32)
                    };
                    lowered_args.push(self.lower_expr(&arg.expr, arg_hint));
                }
                h::Expr::BitfieldIntrinsic {
                    kind,
                    int_ty,
                    args: lowered_args,
                    span,
                }
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if matches!(name.name.as_str(), "mmio" | "mmio_read" | "mmio_write") => {
                let unit_expr = || h::Expr::Lit {
                    lit: h::Literal::Unit,
                    span: span.clone(),
                };
                let first_type_arg = type_args.first().and_then(|ta| match ta {
                    a::TypeArg::Type(t) => Some(self.lower_ty(t)),
                    _ => None,
                });
                let kind = match name.name.as_str() {
                    "mmio" => {
                        let val_ty = first_type_arg.unwrap_or(h::Type::Unit);
                        let addr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, Some(&h::Type::Usize)))
                            .unwrap_or_else(unit_expr);
                        let access = args.get(1).and_then(|a| parse_mmio_access_expr(&a.expr));
                        h::MmioIntrinsicKind::Bind {
                            val_ty,
                            addr: Box::new(addr),
                            access,
                        }
                    }
                    "mmio_read" => {
                        let reg_name = args.first().and_then(|a| match &a.expr.kind {
                            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                                Some(segments[0].name.clone())
                            }
                            _ => None,
                        });
                        let reg_expr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, Some(&h::Type::Usize)))
                            .unwrap_or_else(unit_expr);
                        h::MmioIntrinsicKind::Read {
                            val_ty: first_type_arg,
                            reg_name,
                            reg_expr: Box::new(reg_expr),
                        }
                    }
                    "mmio_write" => {
                        let reg_name = args.first().and_then(|a| match &a.expr.kind {
                            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                                Some(segments[0].name.clone())
                            }
                            _ => None,
                        });
                        let reg_expr = args
                            .first()
                            .map(|a| self.lower_expr(&a.expr, Some(&h::Type::Usize)))
                            .unwrap_or_else(unit_expr);
                        let val_hint = first_type_arg.as_ref();
                        let value = args
                            .get(1)
                            .map(|a| self.lower_expr(&a.expr, val_hint))
                            .unwrap_or_else(unit_expr);
                        h::MmioIntrinsicKind::Write {
                            val_ty: first_type_arg,
                            reg_name,
                            reg_expr: Box::new(reg_expr),
                            value: Box::new(value),
                        }
                    }
                    _ => unreachable!(),
                };
                h::Expr::MmioIntrinsic { kind, span }
            }
            a::ExprKind::BuiltinCall { name, .. } if name.name == "zeroed" => {
                if let Some(ty) = hint {
                    zeroed_hir_expr(ty, &span)
                } else {
                    h::Expr::Lit {
                        lit: h::Literal::Unit,
                        span,
                    }
                }
            }
            a::ExprKind::ArrayLit(elems) => {
                let elem_hint = match hint {
                    Some(h::Type::Array { elem, .. } | h::Type::Slice(elem)) => Some(elem.as_ref()),
                    _ => None,
                };
                let lowered_elems = elems
                    .iter()
                    .map(|e| self.lower_expr(e, elem_hint))
                    .collect();
                h::Expr::ArrayLit {
                    elems: lowered_elems,
                    span,
                }
            }
            a::ExprKind::ArrayRepeat { value, count } => {
                let elem_hint = match hint {
                    Some(h::Type::Array { elem, .. } | h::Type::Slice(elem)) => Some(elem.as_ref()),
                    _ => None,
                };
                let n = eval_const_usize_with_consts(count, &self.int_consts).unwrap_or(0);
                let lowered_val = self.lower_expr(value, elem_hint);
                h::Expr::ArrayLit {
                    elems: vec![lowered_val; n],
                    span,
                }
            }
            a::ExprKind::Cast { expr: inner, ty } => {
                let target_ty = self.lower_ty(ty);
                if matches!(target_ty, h::Type::RawPtr { .. })
                    && matches!(self.peek_expr_type(inner), Some(h::Type::FnPtr { .. }))
                {
                    return h::Expr::Lit {
                        lit: h::Literal::Str(String::new()),
                        span,
                    };
                }
                h::Expr::Cast {
                    expr: Box::new(self.lower_expr(inner, Some(&target_ty))),
                    ty: target_ty,
                    span,
                }
            }
            _ => h::Expr::Lit {
                lit: h::Literal::Unit,
                span,
            },
        };
        self.maybe_coerce_to_interface(expr, lowered, hint)
    }

    fn lower_match_pattern(&self, pat: &a::Pattern, scrut_enum: Option<&str>) -> h::MatchPattern {
        match &pat.kind {
            a::PatternKind::Wildcard => h::MatchPattern::Wildcard,
            a::PatternKind::Ident(id) => {
                if id.name == "_" {
                    return h::MatchPattern::Wildcard;
                }
                if let Some(en) = scrut_enum
                    && self
                        .enum_variants
                        .get(en)
                        .is_some_and(|vm| vm.contains_key(&id.name))
                {
                    return h::MatchPattern::Variant {
                        enum_name: Some(en.to_string()),
                        variant: id.name.clone(),
                        bindings: Vec::new(),
                    };
                }
                if let Some(owner) = self.unit_variant_owners.get(&id.name) {
                    return h::MatchPattern::Variant {
                        enum_name: Some(owner.clone()),
                        variant: id.name.clone(),
                        bindings: Vec::new(),
                    };
                }
                h::MatchPattern::Wildcard
            }
            a::PatternKind::Variant { path, args } => {
                let (enum_name, variant) = if path.len() >= 2 {
                    (
                        Some(path[path.len() - 2].name.clone()),
                        path.last().map(|s| s.name.clone()).unwrap_or_default(),
                    )
                } else {
                    (
                        None,
                        path.first().map(|s| s.name.clone()).unwrap_or_default(),
                    )
                };
                let bindings = args
                    .iter()
                    .map(|p| match &p.kind {
                        a::PatternKind::Ident(id) => id.name.clone(),
                        a::PatternKind::Wildcard => "_".to_string(),
                        _ => "_".to_string(),
                    })
                    .collect();
                h::MatchPattern::Variant {
                    enum_name,
                    variant,
                    bindings,
                }
            }
            a::PatternKind::Literal(lit) => {
                let hlit = match lit {
                    a::Literal::Bool(b) => h::Literal::Bool(*b),
                    a::Literal::Int(raw) => {
                        let v = parse_int_lit(raw).unwrap_or(0);
                        h::Literal::I64(v as i64)
                    }
                    a::Literal::String(s) => h::Literal::Str(s.clone()),
                    a::Literal::Char(c) => h::Literal::I32(*c as i32),
                    a::Literal::Float(raw) => {
                        h::Literal::f64(raw.replace('_', "").parse::<f64>().unwrap_or(0.0))
                    }
                };
                h::MatchPattern::Literal(hlit)
            }
            _ => h::MatchPattern::Wildcard,
        }
    }
}

fn lower_where_predicate(source: &SourceFile, wp: &a::WherePredicate) -> Option<h::WhereClause> {
    let (expr, span) = match wp {
        a::WherePredicate::Requires { expr, span }
        | a::WherePredicate::StaticRequires { expr, span }
        | a::WherePredicate::Ensures { expr, span }
        | a::WherePredicate::StaticEnsures { expr, span }
        | a::WherePredicate::Invariant { expr, span } => (expr, *span),
        a::WherePredicate::TypeBound { .. } => return None,
    };
    let predicate = lower_predicate(expr)?;
    Some(h::WhereClause {
        predicate,
        span: map_span(source, span),
    })
}

fn lower_predicate(expr: &a::Expr) -> Option<h::Predicate> {
    match &expr.kind {
        a::ExprKind::Binary { op, lhs, rhs } => match op {
            a::BinaryOp::And => Some(h::Predicate::And(
                Box::new(lower_predicate(lhs)?),
                Box::new(lower_predicate(rhs)?),
            )),
            a::BinaryOp::Or => Some(h::Predicate::Or(
                Box::new(lower_predicate(lhs)?),
                Box::new(lower_predicate(rhs)?),
            )),
            a::BinaryOp::Eq
            | a::BinaryOp::Ne
            | a::BinaryOp::Lt
            | a::BinaryOp::Le
            | a::BinaryOp::Gt
            | a::BinaryOp::Ge => {
                let cmp = match op {
                    a::BinaryOp::Eq => h::CmpOp::Eq,
                    a::BinaryOp::Ne => h::CmpOp::Ne,
                    a::BinaryOp::Lt => h::CmpOp::Lt,
                    a::BinaryOp::Le => h::CmpOp::Le,
                    a::BinaryOp::Gt => h::CmpOp::Gt,
                    a::BinaryOp::Ge => h::CmpOp::Ge,
                    _ => unreachable!(),
                };
                Some(h::Predicate::Cmp {
                    op: cmp,
                    lhs: lower_contract_term(lhs)?,
                    rhs: lower_contract_term(rhs)?,
                })
            }
            _ => None,
        },
        _ => None,
    }
}

fn lower_contract_term(expr: &a::Expr) -> Option<h::ContractTerm> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(raw)) => {
            Some(h::ContractTerm::Int(parse_int_lit(raw)?))
        }
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
            Some(h::ContractTerm::Var(segments[0].name.clone()))
        }
        a::ExprKind::Field { receiver, field } if field.name == "len" => {
            if let a::ExprKind::Path { segments, .. } = &receiver.kind
                && segments.len() == 1
            {
                return Some(h::ContractTerm::Len(segments[0].name.clone()));
            }
            None
        }
        a::ExprKind::Binary { op, lhs, rhs } => match op {
            a::BinaryOp::Add => Some(h::ContractTerm::Add(
                Box::new(lower_contract_term(lhs)?),
                Box::new(lower_contract_term(rhs)?),
            )),
            a::BinaryOp::Sub => Some(h::ContractTerm::Sub(
                Box::new(lower_contract_term(lhs)?),
                Box::new(lower_contract_term(rhs)?),
            )),
            _ => None,
        },
        _ => None,
    }
}

fn lower_place(source: &SourceFile, expr: &a::Expr) -> Option<h::Place> {
    match &expr.kind {
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => Some(h::Place::var(
            &segments[0].name,
            map_span(source, expr.span),
        )),
        a::ExprKind::Field { receiver, field } => {
            let mut p = lower_place(source, receiver)?;
            p.fields.push(field.name.clone());
            p.span = map_span(source, expr.span);
            Some(p)
        }
        _ => None,
    }
}

fn parse_hir_arith_intrinsic(name: &str) -> Option<h::ArithIntrinsicKind> {
    match name {
        "sat_add" => Some(h::ArithIntrinsicKind::SatAdd),
        "sat_sub" => Some(h::ArithIntrinsicKind::SatSub),
        "sat_mul" => Some(h::ArithIntrinsicKind::SatMul),
        "sat_clamp" => Some(h::ArithIntrinsicKind::SatClamp),
        "wrap_add" => Some(h::ArithIntrinsicKind::WrapAdd),
        "wrap_sub" => Some(h::ArithIntrinsicKind::WrapSub),
        "wrap_mul" => Some(h::ArithIntrinsicKind::WrapMul),
        "checked_add" => Some(h::ArithIntrinsicKind::CheckedAdd),
        "checked_sub" => Some(h::ArithIntrinsicKind::CheckedSub),
        "checked_mul" => Some(h::ArithIntrinsicKind::CheckedMul),
        "checked_div" => Some(h::ArithIntrinsicKind::CheckedDiv),
        _ => None,
    }
}

fn parse_attr_type_name(expr: &a::Expr) -> Option<h::Type> {
    if let a::ExprKind::Path { segments, .. } = &expr.kind
        && segments.len() == 1
    {
        return match segments[0].name.as_str() {
            "u8" => Some(h::Type::U8),
            "u16" => Some(h::Type::U16),
            "u32" => Some(h::Type::U32),
            "u64" => Some(h::Type::U64),
            "i8" => Some(h::Type::I8),
            "i16" => Some(h::Type::I16),
            "i32" => Some(h::Type::I32),
            "i64" => Some(h::Type::I64),
            _ => None,
        };
    }
    None
}

fn parse_mmio_access_expr(expr: &a::Expr) -> Option<h::MmioAccess> {
    if let a::ExprKind::Path { segments, .. } = &expr.kind
        && segments.len() == 1
    {
        return match segments[0].name.as_str() {
            "RO" => Some(h::MmioAccess::Ro),
            "WO" => Some(h::MmioAccess::Wo),
            "RW" => Some(h::MmioAccess::Rw),
            _ => None,
        };
    }
    None
}

fn eval_attr_const_i64(expr: &a::Expr) -> Option<i64> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(raw)) => parse_int_literal_i128(raw).map(|v| v as i64),
        a::ExprKind::Unary {
            op: a::UnaryOp::Neg,
            expr: inner,
        } => eval_attr_const_i64(inner).map(|v| -v),
        _ => None,
    }
}

fn eval_attr_const_u64(expr: &a::Expr) -> Option<u64> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(raw)) => {
            parse_int_literal_i128(raw).and_then(|v| u64::try_from(v).ok())
        }
        _ => None,
    }
}

fn parse_int_literal_i128(raw: &str) -> Option<i128> {
    let cleaned = raw.replace('_', "");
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
