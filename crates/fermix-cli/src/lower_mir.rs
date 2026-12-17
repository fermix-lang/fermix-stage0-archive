//! Lowers `fermix-syntax` AST into `fermix-codegen` low-level MIR for native M1 compilation.

use std::collections::{HashMap, HashSet};

use fermix_abi::{
    AbiType, AbiVersion, EnumDef, EnumLayout, EnumVariantDef, FieldDef, FieldVisibility,
    FrozenStructLayout, StructDef, StructResilience, TargetAbi, compute_enum_layout,
    compute_frozen_layout,
};
use fermix_check::CheckReport;
use fermix_check::span::Span as HSpan;
use fermix_codegen::mir as m;
use fermix_syntax::ast as a;
use fermix_syntax::span::SourceFile;

use crate::lower_hir::parse_int_lit;

#[derive(Debug)]
pub struct LowerError {
    pub message: String,
}

impl std::fmt::Display for LowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

struct TypeCatalog {
    enum_names: HashSet<String>,
    interface_names: HashSet<String>,
    resilient_names: HashSet<String>,
    consts: HashMap<String, (m::MirType, m::ConstValue)>,
    int_consts: HashMap<String, i128>,
    mmio_regs: HashMap<String, (u64, m::MirType)>,
}

pub fn lower_module_to_mir_with_audit(
    source: &SourceFile,
    file: &a::ModuleFile,
    report: &CheckReport,
    audit_contracts: bool,
) -> Result<m::MirModule, LowerError> {
    let mod_name = file
        .module_decl
        .as_ref()
        .map(|d| {
            d.path
                .iter()
                .map(|id| id.name.as_str())
                .collect::<Vec<_>>()
                .join("_")
        })
        .unwrap_or_else(|| "main".to_string());

    // Pre-pass: collect enum, interface, and resilient struct names for accurate type lowering.
    let mut catalog = TypeCatalog {
        enum_names: HashSet::new(),
        interface_names: HashSet::new(),
        resilient_names: HashSet::new(),
        consts: HashMap::new(),
        int_consts: HashMap::new(),
        mmio_regs: HashMap::new(),
    };
    for item in &file.items {
        match &item.kind {
            a::ItemKind::Enum(e) => {
                catalog.enum_names.insert(e.name.name.clone());
            }
            a::ItemKind::Interface(i) => {
                catalog.interface_names.insert(i.name.name.clone());
            }
            a::ItemKind::Struct(s) if s.layout == a::LayoutModifier::Resilient => {
                catalog.resilient_names.insert(s.name.name.clone());
            }
            _ => {}
        }
    }

    // Collect top-level `const` declarations so array lengths and expressions can resolve them.
    for item in &file.items {
        if let a::ItemKind::Const(c) = &item.kind
            && let Ok(cty) = lower_mir_type(&c.ty, &catalog)
        {
            if let Some(ma) = item.attrs.iter().find(|at| at.name.name == "mmio")
                && let Some(addr_expr) = ma.args.first()
                && let Some((_, Some(addr_i128))) =
                    eval_mir_const(addr_expr, &m::MirType::U64, &catalog)
                && let Ok(addr_u64) = u64::try_from(addr_i128)
            {
                catalog
                    .mmio_regs
                    .insert(c.name.name.clone(), (addr_u64, cty.clone()));
            }
            if let Some((cval, iv)) = eval_mir_const(&c.value, &cty, &catalog) {
                catalog.consts.insert(c.name.name.clone(), (cty, cval));
                if let Some(v) = iv {
                    catalog.int_consts.insert(c.name.name.clone(), v);
                }
            }
        }
    }

    let mut mir_mod = m::MirModule::new(mod_name, AbiVersion::new(1, 0));
    let mut struct_fields: HashMap<String, Vec<(String, m::MirType)>> = HashMap::new();
    let mut frozen_layouts: HashMap<String, FrozenStructLayout> = HashMap::new();
    let mut enum_layouts: HashMap<String, EnumLayout> = HashMap::new();
    let mut enum_defs: HashMap<String, m::MirEnumDef> = HashMap::new();
    let mut interface_defs: HashMap<String, m::MirInterfaceDef> = HashMap::new();
    let mut impl_pairs: HashSet<(String, String)> = HashSet::new();
    let mut fn_sigs: HashMap<String, m::MirType> = HashMap::new();
    let mut fn_param_types: HashMap<String, Vec<m::MirType>> = HashMap::new();
    let mut extern_c_fns: HashSet<String> = HashSet::new();
    let target = TargetAbi::host();

    // Pass 1a: lower enum MIR definitions first so enum layouts and struct fields can resolve
    // regardless of declaration order.
    let mut pending_enums: Vec<(&a::EnumDecl, m::MirEnumDef)> = Vec::new();
    let mut pending_structs: Vec<&a::StructDecl> = Vec::new();
    for item in &file.items {
        match &item.kind {
            a::ItemKind::Enum(e) => {
                let mut variants = Vec::with_capacity(e.variants.len());
                for (idx, v) in e.variants.iter().enumerate() {
                    let tag = v
                        .discriminant
                        .as_ref()
                        .and_then(|d| {
                            if let a::ExprKind::Literal(a::Literal::Int(raw)) = &d.kind {
                                parse_int_lit(raw).map(|n| n as u32)
                            } else {
                                None
                            }
                        })
                        .unwrap_or(idx as u32);
                    let payload = match &v.payload {
                        a::VariantPayload::Unit => Vec::new(),
                        a::VariantPayload::Tuple(tys) => {
                            let mut out = Vec::with_capacity(tys.len());
                            for (pi, t) in tys.iter().enumerate() {
                                out.push((format!("f{pi}"), lower_mir_type(t, &catalog)?));
                            }
                            out
                        }
                        a::VariantPayload::Struct(fields) => {
                            let mut out = Vec::with_capacity(fields.len());
                            for f in fields {
                                out.push((f.name.name.clone(), lower_mir_type(&f.ty, &catalog)?));
                            }
                            out
                        }
                    };
                    variants.push(m::MirEnumVariant {
                        name: v.name.name.clone(),
                        tag,
                        payload,
                    });
                }
                let def = m::MirEnumDef {
                    name: e.name.name.clone(),
                    variants,
                };
                enum_defs.insert(e.name.name.clone(), def.clone());
                mir_mod.enums.push(def.clone());
                pending_enums.push((e, def));
            }
            a::ItemKind::Struct(s) => {
                pending_structs.push(s);
            }
            _ => {}
        }
    }

    // Pass 1b: iteratively compute enum ABI layouts and struct ABI layouts in dependency order.
    let mut resolved_enums = vec![false; pending_enums.len()];
    let mut resolved_structs = vec![false; pending_structs.len()];
    let max_rounds = pending_enums.len() + pending_structs.len() + 1;
    for _ in 0..max_rounds {
        let mut progress = false;
        for (idx, (e_ast, mdef)) in pending_enums.iter().enumerate() {
            if resolved_enums[idx] {
                continue;
            }
            let mut abi_variants = Vec::with_capacity(mdef.variants.len());
            let mut all_ok = true;
            for (v_ast, mv) in e_ast.variants.iter().zip(mdef.variants.iter()) {
                let is_tuple = matches!(v_ast.payload, a::VariantPayload::Tuple(_));
                let mut vfields = Vec::with_capacity(mv.payload.len());
                for (fname, fty) in &mv.payload {
                    let Some(aty) = mir_type_to_abi(fty, &frozen_layouts, &enum_layouts) else {
                        all_ok = false;
                        break;
                    };
                    vfields.push(FieldDef::public(fname.clone(), aty));
                }
                if !all_ok {
                    break;
                }
                abi_variants.push(EnumVariantDef {
                    name: mv.name.clone(),
                    tag: mv.tag,
                    is_tuple,
                    fields: vfields,
                });
            }
            if all_ok {
                let edef = EnumDef {
                    module: mir_mod.name.clone(),
                    name: mdef.name.clone(),
                    variants: abi_variants,
                };
                if let Ok(layout) = compute_enum_layout(&edef, &target) {
                    enum_layouts.insert(mdef.name.clone(), layout);
                }
                resolved_enums[idx] = true;
                progress = true;
            }
        }
        for (idx, s) in pending_structs.iter().enumerate() {
            if resolved_structs[idx] {
                continue;
            }
            let mut abi_fields = Vec::with_capacity(s.fields.len());
            let mut mir_fields = Vec::with_capacity(s.fields.len());
            let mut all_ok = true;
            for f in &s.fields {
                let mty = lower_mir_type(&f.ty, &catalog)?;
                let Some(aty) = mir_type_to_abi(&mty, &frozen_layouts, &enum_layouts) else {
                    all_ok = false;
                    break;
                };
                abi_fields.push(FieldDef {
                    name: f.name.name.clone(),
                    ty: aty,
                    visibility: if f.is_pub {
                        FieldVisibility::Public
                    } else {
                        FieldVisibility::Private
                    },
                });
                mir_fields.push((f.name.name.clone(), mty));
            }
            if !all_ok {
                continue;
            }
            struct_fields.insert(s.name.name.clone(), mir_fields.clone());
            let resilience = match s.layout {
                a::LayoutModifier::Resilient => StructResilience::Resilient,
                a::LayoutModifier::Frozen | a::LayoutModifier::Default => StructResilience::Frozen,
            };
            if resilience == StructResilience::Frozen {
                let sdef = StructDef {
                    module: mir_mod.name.clone(),
                    name: s.name.name.clone(),
                    resilience: StructResilience::Frozen,
                    fields: abi_fields,
                };
                if let Ok(layout) = compute_frozen_layout(&sdef, &target) {
                    frozen_layouts.insert(s.name.name.clone(), layout);
                }
                mir_mod.frozen_structs.push(sdef);
            } else {
                mir_mod.resilient_structs.push(m::ResilientStructMir {
                    def: StructDef {
                        module: mir_mod.name.clone(),
                        name: s.name.name.clone(),
                        resilience: StructResilience::Resilient,
                        fields: abi_fields,
                    },
                    default_inits: Vec::new(),
                    field_mir_types: mir_fields,
                });
            }
            resolved_structs[idx] = true;
            progress = true;
        }
        if !progress {
            break;
        }
    }
    for (idx, s) in pending_structs.iter().enumerate() {
        if !resolved_structs[idx] {
            for f in &s.fields {
                let mty = lower_mir_type(&f.ty, &catalog)?;
                if mir_type_to_abi(&mty, &frozen_layouts, &enum_layouts).is_none() {
                    return Err(LowerError {
                        message: format!(
                            "unsupported nested/non-ABI field type `{}` in struct `{}`",
                            f.name.name, s.name.name
                        ),
                    });
                }
            }
        }
    }

    // Pass 1c: collect interfaces, impls, and function signatures.
    for item in &file.items {
        match &item.kind {
            a::ItemKind::Struct(_) | a::ItemKind::Enum(_) => {}
            a::ItemKind::Interface(iface) => {
                let mut methods = Vec::new();
                for sub in &iface.items {
                    if let a::ItemKind::Fn(f) = &sub.kind {
                        // Skip the first `self` parameter (implicit `void *self` in C23 vtable).
                        let mut non_self_params = Vec::new();
                        for (idx, p) in f.params.iter().enumerate() {
                            if idx == 0 && p.name.name == "self" {
                                continue;
                            }
                            non_self_params.push(lower_mir_type(&p.ty, &catalog)?);
                        }
                        let ret_ty = lower_fn_ret_mir_type(f, &catalog, false)?;
                        methods.push(m::MirInterfaceMethod {
                            name: f.name.name.clone(),
                            params: non_self_params,
                            ret_ty,
                        });
                    }
                }
                let def = m::MirInterfaceDef {
                    name: iface.name.name.clone(),
                    methods,
                };
                interface_defs.insert(iface.name.name.clone(), def.clone());
                mir_mod.interfaces.push(def);
            }
            a::ItemKind::Impl(imp) => {
                if let Some(iface_ty) = &imp.interface {
                    let iface_name = type_expr_last_ident(iface_ty);
                    let target_name = type_expr_last_ident(&imp.target);
                    impl_pairs.insert((iface_name, target_name));
                }
            }
            a::ItemKind::Fn(f) => {
                let ret_ty = lower_fn_ret_mir_type(f, &catalog, false)?;
                let mut param_tys = Vec::with_capacity(f.params.len());
                let mut mir_params = Vec::with_capacity(f.params.len());
                for p in &f.params {
                    let mty = lower_mir_type(&p.ty, &catalog)?;
                    let is_resilient = matches!(mty, m::MirType::ResilientHandle(_));
                    param_tys.push(mty.clone());
                    mir_params.push(if p.mode == a::ParamMode::Inout && !is_resilient {
                        m::MirParam::inout(p.name.name.clone(), mty)
                    } else {
                        m::MirParam::new(p.name.name.clone(), mty)
                    });
                }
                fn_param_types.insert(f.name.name.clone(), param_tys);
                fn_sigs.insert(f.name.name.clone(), ret_ty.clone());
                if item.is_extern_c() && f.body.is_none() {
                    extern_c_fns.insert(f.name.name.clone());
                    mir_mod.extern_fns.push(m::MirExternFn {
                        name: f.name.name.clone(),
                        params: mir_params,
                        ret_ty,
                    });
                }
            }
            a::ItemKind::Subscript(s) => {
                let yield_ty = lower_mir_type(&s.yield_type, &catalog)?;
                let ret_ty = if s.yield_mode == a::ParamMode::Inout {
                    m::MirType::MutPtr(Box::new(yield_ty))
                } else {
                    yield_ty
                };
                let mut param_tys = Vec::with_capacity(s.params.len());
                for p in &s.params {
                    param_tys.push(lower_mir_type(&p.ty, &catalog)?);
                }
                fn_param_types.insert(s.name.name.clone(), param_tys);
                fn_sigs.insert(s.name.name.clone(), ret_ty);
            }
            _ => {}
        }
    }

    // Pass 2: lower function bodies and interface impl witness methods.
    for item in &file.items {
        match &item.kind {
            a::ItemKind::Fn(f) if f.body.is_some() => {
                let body = f.body.as_ref().expect("checked is_some");
                let export_c = item.is_export_c();
                let linkage = if f.name.name == "main" {
                    m::Linkage::EntryMain
                } else if export_c || matches!(item.vis, a::Visibility::Export { .. }) {
                    m::Linkage::Exported
                } else {
                    m::Linkage::Internal
                };
                let mir_fn = lower_fn(
                    source,
                    f,
                    body,
                    f.name.name.clone(),
                    linkage,
                    export_c,
                    None,
                    false,
                    None,
                    &catalog,
                    &struct_fields,
                    &enum_defs,
                    &interface_defs,
                    &impl_pairs,
                    &fn_sigs,
                    &fn_param_types,
                    &extern_c_fns,
                    report,
                    audit_contracts,
                )?;
                mir_mod.functions.push(mir_fn);
            }
            a::ItemKind::Subscript(s) if s.body.is_some() => {
                let body = s.body.as_ref().expect("checked is_some");
                let yield_ty = lower_mir_type(&s.yield_type, &catalog)?;
                let ret_override = if s.yield_mode == a::ParamMode::Inout {
                    Some(m::MirType::MutPtr(Box::new(yield_ty)))
                } else {
                    None
                };
                let synth_fn = a::FnDecl {
                    is_comptime: false,
                    name: s.name.clone(),
                    generics: s.generics.clone(),
                    params: s.params.clone(),
                    ret_type: Some(s.yield_type.clone()),
                    error_type: None,
                    using_clause: s.using_clause.clone(),
                    where_clause: s.where_clause.clone(),
                    body: s.body.clone(),
                    span: s.span,
                };
                let mir_fn = lower_fn(
                    source,
                    &synth_fn,
                    body,
                    s.name.name.clone(),
                    m::Linkage::Internal,
                    false,
                    None,
                    false,
                    ret_override,
                    &catalog,
                    &struct_fields,
                    &enum_defs,
                    &interface_defs,
                    &impl_pairs,
                    &fn_sigs,
                    &fn_param_types,
                    &extern_c_fns,
                    report,
                    audit_contracts,
                )?;
                mir_mod.functions.push(mir_fn);
            }
            a::ItemKind::Impl(imp) => {
                if let Some(iface_ty) = &imp.interface {
                    let iface_name = type_expr_last_ident(iface_ty);
                    let concrete_type = type_expr_last_ident(&imp.target);
                    let is_drop_impl = iface_name == "Drop";
                    let mut method_impls = Vec::new();
                    for sub in &imp.items {
                        if let a::ItemKind::Fn(f) = &sub.kind
                            && let Some(body) = &f.body
                        {
                            let mir_fn_name =
                                format!("__impl_{iface_name}_{concrete_type}_{}", f.name.name);
                            let mir_fn = lower_fn(
                                source,
                                f,
                                body,
                                mir_fn_name.clone(),
                                m::Linkage::Internal,
                                false,
                                if is_drop_impl {
                                    None
                                } else {
                                    Some(&concrete_type)
                                },
                                is_drop_impl,
                                None,
                                &catalog,
                                &struct_fields,
                                &enum_defs,
                                &interface_defs,
                                &impl_pairs,
                                &fn_sigs,
                                &fn_param_types,
                                &extern_c_fns,
                                report,
                                audit_contracts,
                            )?;
                            mir_mod.functions.push(mir_fn);
                            method_impls.push((f.name.name.clone(), mir_fn_name));
                        }
                    }
                    if interface_defs.contains_key(&iface_name) {
                        mir_mod.witness_tables.push(m::MirWitnessTable {
                            interface_name: iface_name,
                            concrete_type,
                            method_impls,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    Ok(mir_mod)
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

fn mir_type_to_abi(
    mty: &m::MirType,
    frozen_layouts: &HashMap<String, FrozenStructLayout>,
    enum_layouts: &HashMap<String, EnumLayout>,
) -> Option<AbiType> {
    match mty {
        m::MirType::FrozenStruct(name) => frozen_layouts
            .get(name)
            .map(|layout| AbiType::FrozenStruct(layout.clone())),
        m::MirType::Enum(name) => enum_layouts
            .get(name)
            .map(|layout| AbiType::Enum(layout.clone())),
        m::MirType::Array { elem, len } => Some(AbiType::Array {
            elem: Box::new(mir_type_to_abi(elem, frozen_layouts, enum_layouts)?),
            len: *len,
        }),
        m::MirType::Slice(elem) => Some(AbiType::Slice(Box::new(mir_type_to_abi(
            elem,
            frozen_layouts,
            enum_layouts,
        )?))),
        m::MirType::Result { ok, err } => Some(AbiType::Result {
            ok: Box::new(mir_type_to_abi(ok, frozen_layouts, enum_layouts)?),
            err: Box::new(mir_type_to_abi(err, frozen_layouts, enum_layouts)?),
        }),
        _ => mty.to_abi_type(),
    }
}

fn lower_fn_ret_mir_type(
    f: &a::FnDecl,
    catalog: &TypeCatalog,
    is_entry_main: bool,
) -> Result<m::MirType, LowerError> {
    let ok_ty = match &f.ret_type {
        Some(t) => lower_mir_type(t, catalog)?,
        None => {
            if is_entry_main {
                m::MirType::I32
            } else {
                m::MirType::Unit
            }
        }
    };
    match &f.error_type {
        Some(err_t) => Ok(m::MirType::result(ok_ty, lower_mir_type(err_t, catalog)?)),
        None => Ok(ok_ty),
    }
}

fn lower_mir_type(ty: &a::TypeExpr, catalog: &TypeCatalog) -> Result<m::MirType, LowerError> {
    match &ty.kind {
        a::TypeKind::Unit => Ok(m::MirType::Unit),
        a::TypeKind::Slice { elem } => {
            Ok(m::MirType::Slice(Box::new(lower_mir_type(elem, catalog)?)))
        }
        a::TypeKind::Array { elem, len } => {
            let n = match &len.kind {
                a::ExprKind::Literal(a::Literal::Int(raw)) => {
                    parse_int_lit(raw).unwrap_or(0) as usize
                }
                a::ExprKind::Path { segments, .. } if segments.len() == 1 => catalog
                    .int_consts
                    .get(&segments[0].name)
                    .copied()
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(0),
                _ => 0,
            };
            Ok(m::MirType::Array {
                elem: Box::new(lower_mir_type(elem, catalog)?),
                len: n,
            })
        }
        a::TypeKind::RawPtr { is_mut, target } => {
            if !*is_mut
                && let a::TypeKind::Path(tp) = &target.kind
                && matches!(
                    tp.segments.last().map(|s| s.name.as_str()),
                    Some("u8" | "i8")
                )
            {
                Ok(m::MirType::Str)
            } else {
                Ok(m::MirType::Ptr)
            }
        }
        a::TypeKind::Fn { .. } => Ok(m::MirType::Ptr),
        a::TypeKind::Path(path) => {
            let last = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            if last == "Slice"
                && path.args.len() == 1
                && let a::TypeArg::Type(elem_ty) = &path.args[0]
            {
                return Ok(m::MirType::Slice(Box::new(lower_mir_type(
                    elem_ty, catalog,
                )?)));
            }
            match last {
                "unit" | "void" => Ok(m::MirType::Unit),
                "bool" => Ok(m::MirType::Bool),
                "i8" => Ok(m::MirType::I8),
                "u8" => Ok(m::MirType::U8),
                "i16" => Ok(m::MirType::I16),
                "u16" => Ok(m::MirType::U16),
                "i32" => Ok(m::MirType::I32),
                "u32" => Ok(m::MirType::U32),
                "i64" => Ok(m::MirType::I64),
                "u64" => Ok(m::MirType::U64),
                "isize" => Ok(m::MirType::Isize),
                "usize" => Ok(m::MirType::Usize),
                "f32" => Ok(m::MirType::F32),
                "f64" => Ok(m::MirType::F64),
                "str" | "Str" => Ok(m::MirType::Str),
                other => {
                    if catalog.enum_names.contains(other) {
                        Ok(m::MirType::Enum(other.to_string()))
                    } else if catalog.interface_names.contains(other) {
                        Ok(m::MirType::DynInterface(other.to_string()))
                    } else if catalog.resilient_names.contains(other) {
                        Ok(m::MirType::ResilientHandle(other.to_string()))
                    } else {
                        Ok(m::MirType::FrozenStruct(other.to_string()))
                    }
                }
            }
        }
        other => Err(LowerError {
            message: format!("MIR lowering does not yet support type `{other:?}`"),
        }),
    }
}

enum InoutWriteback {
    FieldChain {
        root_var: String,
        root_ty: Option<m::MirType>,
        fields: Vec<String>,
        tmp_var: String,
    },
    StructFieldIndex {
        struct_var: String,
        field: String,
        index: m::Operand,
        tmp_var: String,
    },
    ArrayIndex {
        arr_var: String,
        is_slice: bool,
        index: m::Operand,
        tmp_var: String,
    },
}

struct FnLowerer<'a> {
    locals: Vec<m::MirLocal>,
    var_types: HashMap<String, m::MirType>,
    local_aliases: HashMap<String, String>,
    witness_self_struct: Option<String>,
    catalog: &'a TypeCatalog,
    struct_fields: &'a HashMap<String, Vec<(String, m::MirType)>>,
    enum_defs: &'a HashMap<String, m::MirEnumDef>,
    interface_defs: &'a HashMap<String, m::MirInterfaceDef>,
    impl_pairs: &'a HashSet<(String, String)>,
    fn_sigs: &'a HashMap<String, m::MirType>,
    fn_param_types: &'a HashMap<String, Vec<m::MirType>>,
    extern_c_fns: &'a HashSet<String>,
    blocks: Vec<m::BasicBlock>,
    cur_label: String,
    cur_stmts: Vec<m::Statement>,
    next_tmp: usize,
    next_bb: usize,
    ret_ty: m::MirType,
    drop_order: Vec<(String, m::MirType, String)>,
    drop_flags: HashMap<String, String>,
    drop_self_struct: Option<String>,
    loop_stack: Vec<(String, String)>,
    mmio_local_tys: HashMap<String, m::MirType>,
}

impl<'a> FnLowerer<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        params: &[m::MirParam],
        ret_ty: m::MirType,
        witness_self_struct: Option<&str>,
        catalog: &'a TypeCatalog,
        struct_fields: &'a HashMap<String, Vec<(String, m::MirType)>>,
        enum_defs: &'a HashMap<String, m::MirEnumDef>,
        interface_defs: &'a HashMap<String, m::MirInterfaceDef>,
        impl_pairs: &'a HashSet<(String, String)>,
        fn_sigs: &'a HashMap<String, m::MirType>,
        fn_param_types: &'a HashMap<String, Vec<m::MirType>>,
        extern_c_fns: &'a HashSet<String>,
    ) -> Self {
        let mut var_types = HashMap::new();
        for p in params {
            var_types.insert(p.name.clone(), p.ty.clone());
        }
        Self {
            locals: Vec::new(),
            var_types,
            local_aliases: HashMap::new(),
            witness_self_struct: witness_self_struct.map(ToString::to_string),
            catalog,
            struct_fields,
            enum_defs,
            interface_defs,
            impl_pairs,
            fn_sigs,
            fn_param_types,
            extern_c_fns,
            blocks: Vec::new(),
            cur_label: "entry".to_string(),
            cur_stmts: Vec::new(),
            next_tmp: 0,
            next_bb: 0,
            ret_ty,
            drop_order: Vec::new(),
            drop_flags: HashMap::new(),
            drop_self_struct: None,
            loop_stack: Vec::new(),
            mmio_local_tys: HashMap::new(),
        }
    }

    fn type_needs_drop(&self, ty: &m::MirType) -> bool {
        let mut visited = HashSet::new();
        self.type_needs_drop_inner(ty, &mut visited)
    }

    fn type_needs_drop_inner(&self, ty: &m::MirType, visited: &mut HashSet<String>) -> bool {
        match ty {
            m::MirType::FrozenStruct(sname) => {
                if !visited.insert(sname.clone()) {
                    return false;
                }
                if self
                    .impl_pairs
                    .contains(&("Drop".to_string(), sname.clone()))
                {
                    return true;
                }
                if let Some(fields) = self.struct_fields.get(sname) {
                    for (_, fty) in fields {
                        if self.type_needs_drop_inner(fty, visited) {
                            return true;
                        }
                    }
                }
                false
            }
            m::MirType::Enum(ename) => self
                .impl_pairs
                .contains(&("Drop".to_string(), ename.clone())),
            _ => false,
        }
    }

    fn register_drop_local(&mut self, local_name: &str, ty: &m::MirType) {
        if !self.type_needs_drop(ty) {
            return;
        }
        let flag = if let Some(existing) = self.drop_flags.get(local_name) {
            existing.clone()
        } else {
            let flag_name = format!("_drop_{local_name}");
            let declared = self.declare_local(&flag_name, m::MirType::Bool);
            self.drop_flags
                .insert(local_name.to_string(), declared.clone());
            self.drop_order
                .push((local_name.to_string(), ty.clone(), declared.clone()));
            declared
        };
        self.cur_stmts.push(m::Statement::Assign {
            dst: flag,
            rvalue: m::Rvalue::Use(m::Operand::Const(m::ConstValue::Bool(true))),
        });
    }

    fn mark_local_moved(&mut self, raw_name: &str) {
        let resolved = self.resolve_var_name(raw_name);
        if let Some(flag) = self.drop_flags.get(&resolved).cloned() {
            self.cur_stmts.push(m::Statement::Assign {
                dst: flag,
                rvalue: m::Rvalue::Use(m::Operand::Const(m::ConstValue::Bool(false))),
            });
        }
    }

    fn mark_expr_moved(&mut self, expr: &a::Expr) {
        if let a::ExprKind::Path { segments, .. } = &expr.kind
            && segments.len() == 1
        {
            self.mark_local_moved(&segments[0].name);
        }
    }

    fn emit_drop_value(&mut self, val_op: m::Operand, ty: &m::MirType) {
        match ty {
            m::MirType::FrozenStruct(sname) => {
                if self
                    .impl_pairs
                    .contains(&("Drop".to_string(), sname.clone()))
                {
                    self.cur_stmts.push(m::Statement::CallVoid {
                        target: m::CallTarget::Local(format!("__impl_Drop_{sname}_drop")),
                        args: vec![val_op],
                    });
                } else {
                    self.emit_drop_struct_fields(val_op, sname);
                }
            }
            m::MirType::Enum(ename)
                if self
                    .impl_pairs
                    .contains(&("Drop".to_string(), ename.clone())) =>
            {
                self.cur_stmts.push(m::Statement::CallVoid {
                    target: m::CallTarget::Local(format!("__impl_Drop_{ename}_drop")),
                    args: vec![val_op],
                });
            }
            _ => {}
        }
    }

    fn emit_drop_struct_fields(&mut self, val_op: m::Operand, sname: &str) {
        let Some(fields) = self.struct_fields.get(sname).cloned() else {
            return;
        };
        for (fname, fty) in fields.into_iter().rev() {
            if !self.type_needs_drop(&fty) {
                continue;
            }
            let field_tmp = self.fresh_tmp(fty.clone());
            self.cur_stmts.push(m::Statement::Assign {
                dst: field_tmp.clone(),
                rvalue: m::Rvalue::FrozenFieldGet {
                    target: val_op.clone(),
                    field: fname,
                },
            });
            self.emit_drop_value(m::Operand::Local(field_tmp), &fty);
        }
    }

    fn emit_scheduled_drops(&mut self, skip_var: Option<&str>) {
        let skip_resolved = skip_var.map(|v| self.resolve_var_name(v));
        let schedule: Vec<(String, m::MirType, String)> =
            self.drop_order.iter().rev().cloned().collect();
        for (var_name, ty, flag_name) in schedule {
            if skip_resolved.as_deref() == Some(var_name.as_str()) {
                continue;
            }
            let do_bb = self.fresh_bb("drop_do");
            let skip_bb = self.fresh_bb("drop_skip");
            self.finish_block(
                m::Terminator::Branch {
                    cond: m::Operand::Local(flag_name.clone()),
                    then_bb: do_bb.clone(),
                    else_bb: skip_bb.clone(),
                },
                do_bb,
            );
            self.cur_stmts.push(m::Statement::Assign {
                dst: flag_name,
                rvalue: m::Rvalue::Use(m::Operand::Const(m::ConstValue::Bool(false))),
            });
            self.emit_drop_value(m::Operand::Local(var_name), &ty);
            self.finish_block(m::Terminator::Goto(skip_bb.clone()), skip_bb);
        }
        if let Some(self_struct) = self.drop_self_struct.clone() {
            self.emit_drop_struct_fields(m::Operand::Local("self".to_string()), &self_struct);
        }
    }

    fn extract_place_chain(
        &self,
        expr: &a::Expr,
    ) -> Result<(String, Vec<String>, m::MirType), LowerError> {
        let mut fields = Vec::new();
        let mut cur = expr;
        while let a::ExprKind::Field { receiver, field } = &cur.kind {
            fields.push(field.name.clone());
            cur = receiver;
        }
        fields.reverse();
        let root_raw = match &cur.kind {
            a::ExprKind::Path { segments, .. } if segments.len() == 1 => &segments[0].name,
            _ => {
                return Err(LowerError {
                    message: "`yield inout` requires a local or field place expression".to_string(),
                });
            }
        };
        let root = self.resolve_var_name(root_raw);
        let mut ty = self
            .var_types
            .get(&root)
            .cloned()
            .unwrap_or(m::MirType::I64);
        for f in &fields {
            if let m::MirType::FrozenStruct(sname) = &ty {
                ty = self
                    .struct_fields
                    .get(sname)
                    .and_then(|fs| fs.iter().find(|(n, _)| n == f))
                    .map(|(_, t)| t.clone())
                    .unwrap_or(m::MirType::I64);
            }
        }
        Ok((root, fields, ty))
    }

    fn lower_addr_of_place(
        &mut self,
        expr: &a::Expr,
    ) -> Result<(m::Operand, m::MirType), LowerError> {
        if let a::ExprKind::Index { receiver, index } = &expr.kind {
            let (root, fields, arr_ty) = self.extract_place_chain(receiver)?;
            let elem_ty = match arr_ty {
                m::MirType::Array { elem, .. } | m::MirType::Slice(elem) => *elem,
                other => other,
            };
            let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
            let ptr_ty = m::MirType::MutPtr(Box::new(elem_ty));
            let dst = self.fresh_tmp(ptr_ty.clone());
            self.cur_stmts.push(m::Statement::Assign {
                dst: dst.clone(),
                rvalue: m::Rvalue::AddrOfIndex {
                    root,
                    fields,
                    index: idx_op,
                },
            });
            return Ok((m::Operand::Local(dst), ptr_ty));
        }
        let (root, fields, place_ty) = self.extract_place_chain(expr)?;
        let ptr_ty = m::MirType::MutPtr(Box::new(place_ty));
        let dst = self.fresh_tmp(ptr_ty.clone());
        self.cur_stmts.push(m::Statement::Assign {
            dst: dst.clone(),
            rvalue: m::Rvalue::AddrOfPlace { root, fields },
        });
        Ok((m::Operand::Local(dst), ptr_ty))
    }

    fn resolve_var_name(&self, name: &str) -> String {
        self.local_aliases
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    fn call_target_for(&self, callee_name: String) -> m::CallTarget {
        if self.extern_c_fns.contains(&callee_name) {
            m::CallTarget::ExternC(callee_name)
        } else {
            m::CallTarget::Local(callee_name)
        }
    }

    fn fresh_tmp(&mut self, ty: m::MirType) -> String {
        let name = format!("_t{}", self.next_tmp);
        self.next_tmp += 1;
        self.locals.push(m::MirLocal::new(name.clone(), ty.clone()));
        self.var_types.insert(name.clone(), ty);
        name
    }

    fn fresh_bb(&mut self, prefix: &str) -> String {
        let label = format!("{prefix}_{}", self.next_bb);
        self.next_bb += 1;
        label
    }

    fn finish_block(&mut self, term: m::Terminator, next_label: String) {
        let label = std::mem::replace(&mut self.cur_label, next_label);
        let statements = std::mem::take(&mut self.cur_stmts);
        self.blocks.push(m::BasicBlock {
            label,
            statements,
            terminator: term,
        });
    }

    fn estimate_bytes(&self, ty: &m::MirType) -> usize {
        match ty {
            m::MirType::Array { elem, len } => self.estimate_bytes(elem).saturating_mul(*len),
            m::MirType::FrozenStruct(sname) => self
                .struct_fields
                .get(sname)
                .map(|fs| fs.iter().map(|(_, ft)| self.estimate_bytes(ft)).sum())
                .unwrap_or(8),
            m::MirType::I64
            | m::MirType::U64
            | m::MirType::F64
            | m::MirType::Isize
            | m::MirType::Usize
            | m::MirType::Ptr
            | m::MirType::Str => 8,
            m::MirType::I8 | m::MirType::U8 | m::MirType::Bool => 1,
            m::MirType::I16 | m::MirType::U16 => 2,
            m::MirType::I32 | m::MirType::U32 | m::MirType::F32 => 4,
            _ => 8,
        }
    }

    fn declare_local(&mut self, name: &str, ty: m::MirType) -> String {
        if let Some(existing) = self.var_types.get(name) {
            if existing == &ty {
                return name.to_string();
            }
            let fresh = format!("{name}__{}", self.next_tmp);
            self.next_tmp += 1;
            self.locals
                .push(m::MirLocal::new(fresh.clone(), ty.clone()));
            self.var_types.insert(fresh.clone(), ty);
            self.local_aliases.insert(name.to_string(), fresh.clone());
            return fresh;
        }
        let local = if self.estimate_bytes(&ty) > 65_536 {
            m::MirLocal::heap_aligned(name.to_string(), ty.clone())
        } else {
            m::MirLocal::new(name.to_string(), ty.clone())
        };
        self.locals.push(local);
        self.var_types.insert(name.to_string(), ty);
        name.to_string()
    }

    fn emit_return_expr(&mut self, expr: &a::Expr) -> Result<(), LowerError> {
        if let a::ExprKind::Fail { error } = &expr.kind {
            return self.emit_fail(error);
        }
        let returned_local = match &expr.kind {
            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                Some(segments[0].name.as_str())
            }
            _ => None,
        };
        let ret_ty = self.ret_ty.clone();
        if let m::MirType::Result { ok, err } = ret_ty {
            let (val_op, val_ty) = self.lower_expr(expr, Some(ok.as_ref()))?;
            let final_op = if val_ty == self.ret_ty {
                val_op
            } else {
                let res_tmp = self.fresh_tmp(self.ret_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: res_tmp.clone(),
                    rvalue: m::Rvalue::ResultOk {
                        ok_ty: *ok,
                        err_ty: *err,
                        value: val_op,
                    },
                });
                m::Operand::Local(res_tmp)
            };
            self.emit_scheduled_drops(returned_local);
            let dead = self.fresh_bb("after_ret");
            self.finish_block(m::Terminator::Return(Some(final_op)), dead);
        } else {
            let (op, _) = self.lower_expr(expr, Some(&ret_ty))?;
            self.emit_scheduled_drops(returned_local);
            let dead = self.fresh_bb("after_ret");
            self.finish_block(m::Terminator::Return(Some(op)), dead);
        }
        Ok(())
    }

    fn emit_fail(&mut self, error_expr: &a::Expr) -> Result<(), LowerError> {
        let (ok_ty, err_ty) = match self.ret_ty.clone() {
            m::MirType::Result { ok, err } => (*ok, *err),
            other => {
                return Err(LowerError {
                    message: format!("`fail` used in non-fallible function returning `{other:?}`"),
                });
            }
        };
        let (err_op, _) = self.lower_expr(error_expr, Some(&err_ty))?;
        let res_tmp = self.fresh_tmp(self.ret_ty.clone());
        self.cur_stmts.push(m::Statement::Assign {
            dst: res_tmp.clone(),
            rvalue: m::Rvalue::ResultErr {
                ok_ty,
                err_ty,
                value: err_op,
            },
        });
        self.emit_scheduled_drops(None);
        let dead = self.fresh_bb("after_fail");
        self.finish_block(
            m::Terminator::Return(Some(m::Operand::Local(res_tmp))),
            dead,
        );
        Ok(())
    }

    fn lower_block(&mut self, blk: &a::Block) -> Result<(), LowerError> {
        for stmt in &blk.stmts {
            self.lower_stmt(stmt)?;
        }
        if let Some(tail) = &blk.tail {
            if matches!(tail.kind, a::ExprKind::Fail { .. }) {
                if let a::ExprKind::Fail { error } = &tail.kind {
                    self.emit_fail(error)?;
                }
            } else if self.ret_ty == m::MirType::Unit
                || matches!(
                    tail.kind,
                    a::ExprKind::For { .. }
                        | a::ExprKind::While { .. }
                        | a::ExprKind::Loop { .. }
                        | a::ExprKind::Assign { .. }
                        | a::ExprKind::If { .. }
                        | a::ExprKind::Yield { .. }
                        | a::ExprKind::Break { .. }
                        | a::ExprKind::Continue
                )
            {
                let wrapped = a::Stmt::new(
                    a::StmtKind::Expr {
                        expr: (**tail).clone(),
                        has_semi: true,
                    },
                    tail.span,
                );
                self.lower_stmt(&wrapped)?;
            } else {
                self.emit_return_expr(tail)?;
            }
        }
        Ok(())
    }

    fn lower_stmt(&mut self, stmt: &a::Stmt) -> Result<(), LowerError> {
        match &stmt.kind {
            a::StmtKind::Let { pattern, ty, value } => {
                let name = match &pattern.kind {
                    a::PatternKind::Ident(id) => id.name.clone(),
                    _ => return Ok(()),
                };
                let hint = match ty {
                    Some(t) => Some(lower_mir_type(t, self.catalog)?),
                    None => None,
                };
                let (op, inferred_ty) = self.lower_expr(value, hint.as_ref())?;
                let final_ty = hint.unwrap_or(inferred_ty);
                if self.type_needs_drop(&final_ty) {
                    self.mark_expr_moved(value);
                }
                let dst = self.declare_local(&name, final_ty.clone());
                if let a::ExprKind::BuiltinCall {
                    name: bname,
                    type_args,
                    ..
                } = &value.kind
                    && bname.name == "mmio"
                    && let Some(a::TypeArg::Type(t)) = type_args.first()
                    && let Ok(mty) = lower_mir_type(t, self.catalog)
                {
                    self.mmio_local_tys.insert(name.clone(), mty);
                }
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::Use(op),
                });
                self.register_drop_local(&dst, &final_ty);
            }
            a::StmtKind::Var { name, ty, value } => {
                let hint = match ty {
                    Some(t) => Some(lower_mir_type(t, self.catalog)?),
                    None => None,
                };
                if let a::ExprKind::BuiltinCall { name: bname, .. } = &value.kind
                    && bname.name == "zeroed"
                    && let Some(final_ty) = hint
                {
                    let dst = self.declare_local(&name.name, final_ty.clone());
                    self.register_drop_local(&dst, &final_ty);
                } else {
                    let (op, inferred_ty) = self.lower_expr(value, hint.as_ref())?;
                    let final_ty = hint.unwrap_or(inferred_ty);
                    if self.type_needs_drop(&final_ty) {
                        self.mark_expr_moved(value);
                    }
                    let dst = self.declare_local(&name.name, final_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::Use(op),
                    });
                    self.register_drop_local(&dst, &final_ty);
                }
            }
            a::StmtKind::Expr { expr, .. } => match &expr.kind {
                a::ExprKind::Return { value } => match value {
                    Some(v) => self.emit_return_expr(v)?,
                    None => {
                        self.emit_scheduled_drops(None);
                        let dead = self.fresh_bb("after_ret");
                        self.finish_block(m::Terminator::Return(None), dead);
                    }
                },
                a::ExprKind::Break { .. } => {
                    let (break_bb, _) =
                        self.loop_stack.last().cloned().ok_or_else(|| LowerError {
                            message: "`break` outside of a loop".to_string(),
                        })?;
                    let dead = self.fresh_bb("after_break");
                    self.finish_block(m::Terminator::Goto(break_bb), dead);
                }
                a::ExprKind::Continue => {
                    let (_, continue_bb) =
                        self.loop_stack.last().cloned().ok_or_else(|| LowerError {
                            message: "`continue` outside of a loop".to_string(),
                        })?;
                    let dead = self.fresh_bb("after_continue");
                    self.finish_block(m::Terminator::Goto(continue_bb), dead);
                }
                a::ExprKind::Yield { is_inout, value } => {
                    if *is_inout {
                        let (ptr_op, _) = self.lower_addr_of_place(value)?;
                        self.emit_scheduled_drops(None);
                        let dead = self.fresh_bb("after_yield");
                        self.finish_block(m::Terminator::Return(Some(ptr_op)), dead);
                    } else {
                        self.emit_return_expr(value)?;
                    }
                }
                a::ExprKind::Fail { error } => {
                    self.emit_fail(error)?;
                }
                a::ExprKind::Assign { op, target, value } => {
                    self.lower_assign(*op, target, value)?;
                }
                a::ExprKind::If {
                    cond,
                    then_branch,
                    else_branch,
                    ..
                } => {
                    let (cond_op, _) = self.lower_expr(cond, Some(&m::MirType::Bool))?;
                    let then_bb = self.fresh_bb("then");
                    let else_bb = self.fresh_bb("else");
                    let join_bb = self.fresh_bb("join");

                    self.finish_block(
                        m::Terminator::Branch {
                            cond: cond_op,
                            then_bb: then_bb.clone(),
                            else_bb: else_bb.clone(),
                        },
                        then_bb,
                    );
                    self.lower_block(then_branch)?;
                    self.finish_block(m::Terminator::Goto(join_bb.clone()), else_bb);
                    if let Some(eb) = else_branch {
                        match &eb.kind {
                            a::ExprKind::Block(b) => self.lower_block(b)?,
                            _ => {
                                let wrapped = a::Stmt::new(
                                    a::StmtKind::Expr {
                                        expr: (**eb).clone(),
                                        has_semi: true,
                                    },
                                    eb.span,
                                );
                                self.lower_stmt(&wrapped)?;
                            }
                        }
                    }
                    self.finish_block(m::Terminator::Goto(join_bb.clone()), join_bb);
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
                            inclusive,
                        } = &iter.kind
                    {
                        let (s_op, _) = self.lower_expr(s, Some(&m::MirType::I64))?;
                        let (e_op, _) = self.lower_expr(e, Some(&m::MirType::I64))?;
                        if !*inclusive && !block_has_control_flow(body) {
                            let prev_var_ty =
                                self.var_types.insert(var_id.name.clone(), m::MirType::I64);
                            let saved_stmts = std::mem::take(&mut self.cur_stmts);
                            for bs in &body.stmts {
                                self.lower_stmt(bs)?;
                            }
                            let loop_stmts = std::mem::replace(&mut self.cur_stmts, saved_stmts);
                            match prev_var_ty {
                                Some(old_ty) => {
                                    self.var_types.insert(var_id.name.clone(), old_ty);
                                }
                                None => {
                                    self.var_types.remove(&var_id.name);
                                }
                            }
                            self.cur_stmts.push(m::Statement::ForRange {
                                var: var_id.name.clone(),
                                start: s_op,
                                end: e_op,
                                body: loop_stmts,
                            });
                        } else {
                            let idx_var = self.declare_local(&var_id.name, m::MirType::I64);
                            let end_tmp = self.fresh_tmp(m::MirType::I64);
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: idx_var.clone(),
                                rvalue: m::Rvalue::Use(s_op),
                            });
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: end_tmp.clone(),
                                rvalue: m::Rvalue::Use(e_op),
                            });

                            let head_bb = self.fresh_bb("for_head");
                            let body_bb = self.fresh_bb("for_body");
                            let step_bb = self.fresh_bb("for_step");
                            let exit_bb = self.fresh_bb("for_exit");

                            self.finish_block(
                                m::Terminator::Goto(head_bb.clone()),
                                head_bb.clone(),
                            );
                            let cond_tmp = self.fresh_tmp(m::MirType::Bool);
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: cond_tmp.clone(),
                                rvalue: m::Rvalue::Binary {
                                    op: if *inclusive {
                                        m::BinOp::Le
                                    } else {
                                        m::BinOp::Lt
                                    },
                                    lhs: m::Operand::Local(idx_var.clone()),
                                    rhs: m::Operand::Local(end_tmp),
                                },
                            });
                            self.finish_block(
                                m::Terminator::Branch {
                                    cond: m::Operand::Local(cond_tmp),
                                    then_bb: body_bb.clone(),
                                    else_bb: exit_bb.clone(),
                                },
                                body_bb,
                            );
                            self.loop_stack.push((exit_bb.clone(), step_bb.clone()));
                            self.lower_block(body)?;
                            self.loop_stack.pop();
                            self.finish_block(m::Terminator::Goto(step_bb.clone()), step_bb);
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: idx_var.clone(),
                                rvalue: m::Rvalue::Binary {
                                    op: m::BinOp::Add,
                                    lhs: m::Operand::Local(idx_var),
                                    rhs: m::Operand::Const(m::ConstValue::I64(1)),
                                },
                            });
                            self.finish_block(m::Terminator::Goto(head_bb), exit_bb);
                        }
                    }
                }
                a::ExprKind::While { cond, body } => {
                    let head_bb = self.fresh_bb("while_head");
                    let body_bb = self.fresh_bb("while_body");
                    let exit_bb = self.fresh_bb("while_exit");

                    self.finish_block(m::Terminator::Goto(head_bb.clone()), head_bb.clone());
                    let (cond_op, _) = self.lower_expr(cond, Some(&m::MirType::Bool))?;
                    self.finish_block(
                        m::Terminator::Branch {
                            cond: cond_op,
                            then_bb: body_bb.clone(),
                            else_bb: exit_bb.clone(),
                        },
                        body_bb,
                    );
                    self.loop_stack.push((exit_bb.clone(), head_bb.clone()));
                    self.lower_block(body)?;
                    self.loop_stack.pop();
                    self.finish_block(m::Terminator::Goto(head_bb), exit_bb);
                }
                a::ExprKind::Loop { max_iters, body } => {
                    if let Some(mexpr) = max_iters {
                        let (max_op, _) = self.lower_expr(mexpr, Some(&m::MirType::U64))?;
                        let idx_var = self.fresh_tmp(m::MirType::U64);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: idx_var.clone(),
                            rvalue: m::Rvalue::Use(m::Operand::Const(m::ConstValue::U64(0))),
                        });
                        let head_bb = self.fresh_bb("lmax_head");
                        let body_bb = self.fresh_bb("lmax_body");
                        let step_bb = self.fresh_bb("lmax_step");
                        let exit_bb = self.fresh_bb("lmax_exit");
                        self.finish_block(m::Terminator::Goto(head_bb.clone()), head_bb.clone());
                        let cond_tmp = self.fresh_tmp(m::MirType::Bool);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: cond_tmp.clone(),
                            rvalue: m::Rvalue::Binary {
                                op: m::BinOp::Lt,
                                lhs: m::Operand::Local(idx_var.clone()),
                                rhs: max_op,
                            },
                        });
                        self.finish_block(
                            m::Terminator::Branch {
                                cond: m::Operand::Local(cond_tmp),
                                then_bb: body_bb.clone(),
                                else_bb: exit_bb.clone(),
                            },
                            body_bb,
                        );
                        self.loop_stack.push((exit_bb.clone(), step_bb.clone()));
                        self.lower_block(body)?;
                        self.loop_stack.pop();
                        self.finish_block(m::Terminator::Goto(step_bb.clone()), step_bb);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: idx_var.clone(),
                            rvalue: m::Rvalue::Binary {
                                op: m::BinOp::Add,
                                lhs: m::Operand::Local(idx_var),
                                rhs: m::Operand::Const(m::ConstValue::U64(1)),
                            },
                        });
                        self.finish_block(m::Terminator::Goto(head_bb), exit_bb);
                    } else {
                        let head_bb = self.fresh_bb("loop_head");
                        let exit_bb = self.fresh_bb("loop_exit");
                        self.finish_block(m::Terminator::Goto(head_bb.clone()), head_bb.clone());
                        self.loop_stack.push((exit_bb.clone(), head_bb.clone()));
                        self.lower_block(body)?;
                        self.loop_stack.pop();
                        self.finish_block(m::Terminator::Goto(head_bb), exit_bb);
                    }
                }
                a::ExprKind::BuiltinCall { name, args, .. } if name.name == "parallel" => {
                    let all_straight_line = args.iter().all(|arg| match &arg.expr.kind {
                        a::ExprKind::Block(b) => !block_has_control_flow(b),
                        _ => !expr_has_control_flow(&arg.expr),
                    });
                    if all_straight_line {
                        let mut lowered_branches = Vec::with_capacity(args.len());
                        for arg in args {
                            let saved_aliases = self.local_aliases.clone();
                            let saved_stmts = std::mem::take(&mut self.cur_stmts);
                            match &arg.expr.kind {
                                a::ExprKind::Block(b) => {
                                    self.lower_block(b)?;
                                }
                                _ => {
                                    let _ = self.lower_expr(&arg.expr, None)?;
                                }
                            }
                            let branch_stmts = std::mem::replace(&mut self.cur_stmts, saved_stmts);
                            self.local_aliases = saved_aliases;
                            lowered_branches.push(branch_stmts);
                        }
                        self.cur_stmts.push(m::Statement::Parallel {
                            branches: lowered_branches,
                        });
                    } else {
                        for arg in args {
                            let saved_aliases = self.local_aliases.clone();
                            match &arg.expr.kind {
                                a::ExprKind::Block(b) => {
                                    self.lower_block(b)?;
                                }
                                _ => {
                                    let _ = self.lower_expr(&arg.expr, None)?;
                                }
                            }
                            self.local_aliases = saved_aliases;
                        }
                    }
                }
                a::ExprKind::BuiltinCall { name, args, .. } if name.name == "print" => {
                    if args.len() != 2 {
                        return Err(LowerError {
                            message: "@print expects 2 arguments: @print(\"label\", value)"
                                .to_string(),
                        });
                    }
                    let label = match &args[0].expr.kind {
                        a::ExprKind::Literal(a::Literal::String(s)) => s.clone(),
                        _ => "val".to_string(),
                    };
                    let (val_op, val_ty) = self.lower_expr(&args[1].expr, None)?;
                    self.cur_stmts.push(m::Statement::PrintLine {
                        label,
                        value: val_op,
                        ty: val_ty,
                    });
                }
                a::ExprKind::Call { callee, args } => {
                    let callee_name = match &callee.kind {
                        a::ExprKind::Path { segments, .. } => {
                            segments.last().map(|s| s.name.clone()).unwrap_or_default()
                        }
                        _ => {
                            return Err(LowerError {
                                message: "indirect calls not supported in M1 MIR".to_string(),
                            });
                        }
                    };
                    let param_hints = self.fn_param_types.get(&callee_name).cloned();
                    let (margs, writebacks) = self.lower_call_args(args, param_hints.as_deref())?;
                    let target = self.call_target_for(callee_name);
                    self.cur_stmts.push(m::Statement::CallVoid {
                        target,
                        args: margs,
                    });
                    self.emit_inout_writebacks(writebacks)?;
                }
                a::ExprKind::MethodCall {
                    receiver,
                    method,
                    args,
                    ..
                } => {
                    let (recv_op, recv_ty) = self.lower_expr(receiver, None)?;
                    if let m::MirType::DynInterface(iface_name) = recv_ty {
                        let param_hints = self
                            .interface_defs
                            .get(&iface_name)
                            .and_then(|d| d.methods.iter().find(|m| m.name == method.name))
                            .map(|m| m.params.clone());
                        let (margs, writebacks) =
                            self.lower_call_args(args, param_hints.as_deref())?;
                        self.cur_stmts.push(m::Statement::DynCallVoid {
                            receiver: recv_op,
                            interface_name: iface_name,
                            method: method.name.clone(),
                            args: margs,
                        });
                        self.emit_inout_writebacks(writebacks)?;
                    } else {
                        let _ = self.lower_expr(expr, None)?;
                    }
                }
                _ => {
                    let _ = self.lower_expr(expr, None)?;
                }
            },
            a::StmtKind::Empty | a::StmtKind::Defer { .. } | a::StmtKind::Item(_) => {}
        }
        Ok(())
    }

    fn assign_op_to_binop(op: a::AssignOp) -> Option<m::BinOp> {
        match op {
            a::AssignOp::Assign => None,
            a::AssignOp::AddAssign => Some(m::BinOp::Add),
            a::AssignOp::SubAssign => Some(m::BinOp::Sub),
            a::AssignOp::MulAssign => Some(m::BinOp::Mul),
            a::AssignOp::DivAssign => Some(m::BinOp::Div),
            a::AssignOp::RemAssign => Some(m::BinOp::Rem),
            a::AssignOp::BitAndAssign => Some(m::BinOp::BitAnd),
            a::AssignOp::BitOrAssign => Some(m::BinOp::BitOr),
            a::AssignOp::BitXorAssign => Some(m::BinOp::BitXor),
            a::AssignOp::ShlAssign => Some(m::BinOp::Shl),
            a::AssignOp::ShrAssign => Some(m::BinOp::Shr),
        }
    }

    fn lookup_struct_field_type(
        &self,
        struct_ty: &m::MirType,
        field_name: &str,
    ) -> Option<m::MirType> {
        let sname = match struct_ty {
            m::MirType::FrozenStruct(s) | m::MirType::ResilientHandle(s) => s,
            _ => return None,
        };
        self.struct_fields
            .get(sname)
            .and_then(|fs| fs.iter().find(|(n, _)| n == field_name))
            .map(|(_, t)| t.clone())
    }

    fn lower_call_args(
        &mut self,
        args: &[a::CallArg],
        param_hints: Option<&[m::MirType]>,
    ) -> Result<(Vec<m::Operand>, Vec<InoutWriteback>), LowerError> {
        let mut margs = Vec::with_capacity(args.len());
        let mut writebacks = Vec::new();
        for (idx, arg) in args.iter().enumerate() {
            let phint = param_hints.and_then(|ps| ps.get(idx));
            if arg.mode == a::ArgMode::Inout {
                match &arg.expr.kind {
                    a::ExprKind::Field { .. } => {
                        let mut field_chain = Vec::new();
                        let mut cur = &arg.expr;
                        while let a::ExprKind::Field { receiver, field } = &cur.kind {
                            field_chain.push(field.name.clone());
                            cur = receiver;
                        }
                        field_chain.reverse();
                        let (op, op_ty) = self.lower_expr(&arg.expr, phint)?;
                        if let a::ExprKind::Path { segments, .. } = &cur.kind
                            && segments.len() == 1
                            && let m::Operand::Local(ref tmp_var) = op
                            && !matches!(op_ty, m::MirType::ResilientHandle(_))
                        {
                            let root_var = self.resolve_var_name(&segments[0].name);
                            let root_ty = self.var_types.get(&root_var).cloned();
                            writebacks.push(InoutWriteback::FieldChain {
                                root_var,
                                root_ty,
                                fields: field_chain,
                                tmp_var: tmp_var.clone(),
                            });
                        }
                        margs.push(op);
                    }
                    a::ExprKind::Index { receiver, index } => {
                        if let a::ExprKind::Field {
                            receiver: srecv,
                            field,
                        } = &receiver.kind
                            && let a::ExprKind::Path { segments, .. } = &srecv.kind
                            && segments.len() == 1
                        {
                            let struct_var = self.resolve_var_name(&segments[0].name);
                            let elem_ty = match self.var_types.get(&struct_var) {
                                Some(
                                    m::MirType::FrozenStruct(sname)
                                    | m::MirType::ResilientHandle(sname),
                                ) => self
                                    .struct_fields
                                    .get(sname)
                                    .and_then(|fs| fs.iter().find(|(n, _)| n == &field.name))
                                    .and_then(|(_, ft)| match ft {
                                        m::MirType::Array { elem, .. } => Some((**elem).clone()),
                                        _ => None,
                                    }),
                                _ => None,
                            }
                            .or_else(|| phint.cloned())
                            .unwrap_or(m::MirType::I64);
                            let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
                            let tmp_var = self.fresh_tmp(elem_ty.clone());
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: tmp_var.clone(),
                                rvalue: m::Rvalue::FrozenFieldIndexGet {
                                    target: m::Operand::Local(struct_var.clone()),
                                    field: field.name.clone(),
                                    index: idx_op.clone(),
                                },
                            });
                            if !matches!(elem_ty, m::MirType::ResilientHandle(_)) {
                                writebacks.push(InoutWriteback::StructFieldIndex {
                                    struct_var,
                                    field: field.name.clone(),
                                    index: idx_op,
                                    tmp_var: tmp_var.clone(),
                                });
                            }
                            margs.push(m::Operand::Local(tmp_var));
                        } else if let a::ExprKind::Path { segments, .. } = &receiver.kind
                            && segments.len() == 1
                        {
                            let arr_var = self.resolve_var_name(&segments[0].name);
                            let (is_slice, elem_ty) = match self.var_types.get(&arr_var) {
                                Some(m::MirType::Array { elem, .. }) => (false, (**elem).clone()),
                                Some(m::MirType::Slice(elem)) => (true, (**elem).clone()),
                                _ => (false, phint.cloned().unwrap_or(m::MirType::I64)),
                            };
                            let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
                            let tmp_var = self.fresh_tmp(elem_ty.clone());
                            let get_rval = if is_slice {
                                m::Rvalue::SliceIndex {
                                    slice: m::Operand::Local(arr_var.clone()),
                                    index: idx_op.clone(),
                                }
                            } else {
                                m::Rvalue::ArrayGet {
                                    array: m::Operand::Local(arr_var.clone()),
                                    index: idx_op.clone(),
                                }
                            };
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: tmp_var.clone(),
                                rvalue: get_rval,
                            });
                            if !matches!(elem_ty, m::MirType::ResilientHandle(_)) {
                                writebacks.push(InoutWriteback::ArrayIndex {
                                    arr_var,
                                    is_slice,
                                    index: idx_op,
                                    tmp_var: tmp_var.clone(),
                                });
                            }
                            margs.push(m::Operand::Local(tmp_var));
                        } else {
                            margs.push(self.lower_expr(&arg.expr, phint)?.0);
                        }
                    }
                    _ => {
                        margs.push(self.lower_expr(&arg.expr, phint)?.0);
                    }
                }
            } else {
                margs.push(self.lower_expr(&arg.expr, phint)?.0);
                if arg.mode == a::ArgMode::Sink {
                    self.mark_expr_moved(&arg.expr);
                }
            }
        }
        Ok((margs, writebacks))
    }

    fn store_field_chain_operand(
        &mut self,
        cur_var: String,
        cur_ty: Option<m::MirType>,
        fields: &[String],
        val_op: m::Operand,
    ) -> Result<(), LowerError> {
        let Some((first_field, rest)) = fields.split_first() else {
            return Err(LowerError {
                message: "empty field write-back path in M1 MIR".to_string(),
            });
        };
        if rest.is_empty() {
            if let Some(m::MirType::ResilientHandle(sname)) = cur_ty {
                self.cur_stmts.push(m::Statement::ResilientLocalFieldSet {
                    self_ptr: m::Operand::Local(cur_var),
                    struct_name: sname,
                    field: first_field.clone(),
                    value: val_op,
                });
            } else {
                self.cur_stmts.push(m::Statement::FrozenFieldSet {
                    dst_struct: cur_var,
                    field: first_field.clone(),
                    value: val_op,
                });
            }
            return Ok(());
        }
        if let Some(ref root_ty @ m::MirType::FrozenStruct(_)) = cur_ty {
            let mut all_frozen = true;
            let mut step_ty = Some(root_ty.clone());
            for (idx, fname) in fields.iter().enumerate() {
                step_ty = step_ty
                    .as_ref()
                    .and_then(|ty| self.lookup_struct_field_type(ty, fname));
                if idx + 1 < fields.len() && !matches!(step_ty, Some(m::MirType::FrozenStruct(_))) {
                    all_frozen = false;
                    break;
                }
            }
            if all_frozen {
                let leaf_ty = step_ty.unwrap_or(m::MirType::I64);
                let ptr_tmp = self.fresh_tmp(m::MirType::MutPtr(Box::new(leaf_ty)));
                self.cur_stmts.push(m::Statement::Assign {
                    dst: ptr_tmp.clone(),
                    rvalue: m::Rvalue::AddrOfPlace {
                        root: cur_var,
                        fields: fields.to_vec(),
                    },
                });
                self.cur_stmts.push(m::Statement::PtrStore {
                    ptr: m::Operand::Local(ptr_tmp),
                    value: val_op,
                });
                return Ok(());
            }
        }
        let next_ty = cur_ty
            .as_ref()
            .and_then(|ty| self.lookup_struct_field_type(ty, first_field))
            .ok_or_else(|| LowerError {
                message: format!(
                    "nested field write-back target `{first_field}` has unknown struct type"
                ),
            })?;
        let next_var = self.fresh_tmp(next_ty.clone());
        match &cur_ty {
            Some(m::MirType::ResilientHandle(sname)) => {
                self.cur_stmts.push(m::Statement::Assign {
                    dst: next_var.clone(),
                    rvalue: m::Rvalue::ResilientLocalFieldGet {
                        self_ptr: m::Operand::Local(cur_var.clone()),
                        struct_name: sname.clone(),
                        field: first_field.clone(),
                    },
                });
            }
            Some(m::MirType::FrozenStruct(_)) => {
                self.cur_stmts.push(m::Statement::Assign {
                    dst: next_var.clone(),
                    rvalue: m::Rvalue::FrozenFieldGet {
                        target: m::Operand::Local(cur_var.clone()),
                        field: first_field.clone(),
                    },
                });
            }
            _ => {
                return Err(LowerError {
                    message: "nested field write-back requires a struct receiver".to_string(),
                });
            }
        }
        let needs_writeback = !matches!(next_ty, m::MirType::ResilientHandle(_));
        self.store_field_chain_operand(next_var.clone(), Some(next_ty), rest, val_op)?;
        if needs_writeback {
            match cur_ty {
                Some(m::MirType::ResilientHandle(sname)) => {
                    self.cur_stmts.push(m::Statement::ResilientLocalFieldSet {
                        self_ptr: m::Operand::Local(cur_var),
                        struct_name: sname,
                        field: first_field.clone(),
                        value: m::Operand::Local(next_var),
                    });
                }
                Some(m::MirType::FrozenStruct(_)) => {
                    self.cur_stmts.push(m::Statement::FrozenFieldSet {
                        dst_struct: cur_var,
                        field: first_field.clone(),
                        value: m::Operand::Local(next_var),
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn emit_inout_writebacks(&mut self, writebacks: Vec<InoutWriteback>) -> Result<(), LowerError> {
        for wb in writebacks {
            match wb {
                InoutWriteback::FieldChain {
                    root_var,
                    root_ty,
                    fields,
                    tmp_var,
                } => {
                    self.store_field_chain_operand(
                        root_var,
                        root_ty,
                        &fields,
                        m::Operand::Local(tmp_var),
                    )?;
                }
                InoutWriteback::StructFieldIndex {
                    struct_var,
                    field,
                    index,
                    tmp_var,
                } => {
                    self.cur_stmts.push(m::Statement::FrozenFieldIndexSet {
                        dst_struct: struct_var,
                        field,
                        index,
                        value: m::Operand::Local(tmp_var),
                    });
                }
                InoutWriteback::ArrayIndex {
                    arr_var,
                    is_slice,
                    index,
                    tmp_var,
                } => {
                    if is_slice {
                        self.cur_stmts.push(m::Statement::SliceSet {
                            dst_slice: arr_var,
                            index,
                            value: m::Operand::Local(tmp_var),
                        });
                    } else {
                        self.cur_stmts.push(m::Statement::ArraySet {
                            dst_array: arr_var,
                            index,
                            value: m::Operand::Local(tmp_var),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn lower_field_chain_assign(
        &mut self,
        cur_var: String,
        cur_ty: Option<m::MirType>,
        fields: &[String],
        op: a::AssignOp,
        value: &a::Expr,
    ) -> Result<(), LowerError> {
        let Some((first_field, rest)) = fields.split_first() else {
            return Err(LowerError {
                message: "empty field assignment path in M1 MIR".to_string(),
            });
        };

        if rest.is_empty() {
            if let Some(m::MirType::ResilientHandle(sname)) = cur_ty {
                let fhint = self
                    .struct_fields
                    .get(&sname)
                    .and_then(|fs| fs.iter().find(|(n, _)| n == first_field))
                    .map(|(_, t)| t.clone());
                let (rhs_op, rhs_ty) = self.lower_expr(value, fhint.as_ref())?;
                let field_ty = fhint.unwrap_or(rhs_ty);
                let final_val = if let Some(mop) = Self::assign_op_to_binop(op) {
                    let cur_tmp = self.fresh_tmp(field_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: cur_tmp.clone(),
                        rvalue: m::Rvalue::ResilientLocalFieldGet {
                            self_ptr: m::Operand::Local(cur_var.clone()),
                            struct_name: sname.clone(),
                            field: first_field.clone(),
                        },
                    });
                    let res_tmp = self.fresh_tmp(field_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Binary {
                            op: mop,
                            lhs: m::Operand::Local(cur_tmp),
                            rhs: rhs_op,
                        },
                    });
                    m::Operand::Local(res_tmp)
                } else {
                    if self.type_needs_drop(&field_ty) {
                        let old_tmp = self.fresh_tmp(field_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: old_tmp.clone(),
                            rvalue: m::Rvalue::ResilientLocalFieldGet {
                                self_ptr: m::Operand::Local(cur_var.clone()),
                                struct_name: sname.clone(),
                                field: first_field.clone(),
                            },
                        });
                        self.emit_drop_value(m::Operand::Local(old_tmp), &field_ty);
                    }
                    rhs_op
                };
                self.cur_stmts.push(m::Statement::ResilientLocalFieldSet {
                    self_ptr: m::Operand::Local(cur_var),
                    struct_name: sname,
                    field: first_field.clone(),
                    value: final_val,
                });
                if op == a::AssignOp::Assign && self.type_needs_drop(&field_ty) {
                    self.mark_expr_moved(value);
                }
                return Ok(());
            }

            let fhint = cur_ty
                .as_ref()
                .and_then(|ty| self.lookup_struct_field_type(ty, first_field));
            let (rhs_op, rhs_ty) = self.lower_expr(value, fhint.as_ref())?;
            let field_ty = fhint.unwrap_or(rhs_ty);
            let final_val = if let Some(mop) = Self::assign_op_to_binop(op) {
                let cur_tmp = self.fresh_tmp(field_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: cur_tmp.clone(),
                    rvalue: m::Rvalue::FrozenFieldGet {
                        target: m::Operand::Local(cur_var.clone()),
                        field: first_field.clone(),
                    },
                });
                let res_tmp = self.fresh_tmp(field_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: res_tmp.clone(),
                    rvalue: m::Rvalue::Binary {
                        op: mop,
                        lhs: m::Operand::Local(cur_tmp),
                        rhs: rhs_op,
                    },
                });
                m::Operand::Local(res_tmp)
            } else {
                if self.type_needs_drop(&field_ty) {
                    let old_tmp = self.fresh_tmp(field_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: old_tmp.clone(),
                        rvalue: m::Rvalue::FrozenFieldGet {
                            target: m::Operand::Local(cur_var.clone()),
                            field: first_field.clone(),
                        },
                    });
                    self.emit_drop_value(m::Operand::Local(old_tmp), &field_ty);
                }
                rhs_op
            };
            self.cur_stmts.push(m::Statement::FrozenFieldSet {
                dst_struct: cur_var,
                field: first_field.clone(),
                value: final_val,
            });
            if op == a::AssignOp::Assign && self.type_needs_drop(&field_ty) {
                self.mark_expr_moved(value);
            }
            return Ok(());
        }

        // Fast path for nested frozen structs: take address of leaf place directly.
        if let Some(ref root_ty @ m::MirType::FrozenStruct(_)) = cur_ty {
            let mut all_frozen = true;
            let mut step_ty = Some(root_ty.clone());
            for (idx, fname) in fields.iter().enumerate() {
                step_ty = step_ty
                    .as_ref()
                    .and_then(|ty| self.lookup_struct_field_type(ty, fname));
                if idx + 1 < fields.len() && !matches!(step_ty, Some(m::MirType::FrozenStruct(_))) {
                    all_frozen = false;
                    break;
                }
            }
            if all_frozen {
                let (rhs_op, rhs_ty) = self.lower_expr(value, step_ty.as_ref())?;
                let leaf_ty = step_ty.unwrap_or(rhs_ty);
                let ptr_ty = m::MirType::MutPtr(Box::new(leaf_ty.clone()));
                let ptr_tmp = self.fresh_tmp(ptr_ty);
                self.cur_stmts.push(m::Statement::Assign {
                    dst: ptr_tmp.clone(),
                    rvalue: m::Rvalue::AddrOfPlace {
                        root: cur_var,
                        fields: fields.to_vec(),
                    },
                });
                let final_val = if let Some(mop) = Self::assign_op_to_binop(op) {
                    let cur_tmp = self.fresh_tmp(leaf_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: cur_tmp.clone(),
                        rvalue: m::Rvalue::DerefPtr(m::Operand::Local(ptr_tmp.clone())),
                    });
                    let res_tmp = self.fresh_tmp(leaf_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Binary {
                            op: mop,
                            lhs: m::Operand::Local(cur_tmp),
                            rhs: rhs_op,
                        },
                    });
                    m::Operand::Local(res_tmp)
                } else {
                    if self.type_needs_drop(&leaf_ty) {
                        let old_tmp = self.fresh_tmp(leaf_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: old_tmp.clone(),
                            rvalue: m::Rvalue::DerefPtr(m::Operand::Local(ptr_tmp.clone())),
                        });
                        self.emit_drop_value(m::Operand::Local(old_tmp), &leaf_ty);
                    }
                    rhs_op
                };
                self.cur_stmts.push(m::Statement::PtrStore {
                    ptr: m::Operand::Local(ptr_tmp),
                    value: final_val,
                });
                if op == a::AssignOp::Assign && self.type_needs_drop(&leaf_ty) {
                    self.mark_expr_moved(value);
                }
                return Ok(());
            }
        }

        // General nested path involving resilient structs: read intermediate field,
        // recurse on the remaining chain, and write back if the intermediate is by-value.
        let next_ty = cur_ty
            .as_ref()
            .and_then(|ty| self.lookup_struct_field_type(ty, first_field))
            .ok_or_else(|| LowerError {
                message: format!(
                    "nested field assignment target `{first_field}` has unknown struct type"
                ),
            })?;
        let next_var = self.fresh_tmp(next_ty.clone());
        match &cur_ty {
            Some(m::MirType::ResilientHandle(sname)) => {
                self.cur_stmts.push(m::Statement::Assign {
                    dst: next_var.clone(),
                    rvalue: m::Rvalue::ResilientLocalFieldGet {
                        self_ptr: m::Operand::Local(cur_var.clone()),
                        struct_name: sname.clone(),
                        field: first_field.clone(),
                    },
                });
            }
            Some(m::MirType::FrozenStruct(_)) => {
                self.cur_stmts.push(m::Statement::Assign {
                    dst: next_var.clone(),
                    rvalue: m::Rvalue::FrozenFieldGet {
                        target: m::Operand::Local(cur_var.clone()),
                        field: first_field.clone(),
                    },
                });
            }
            _ => {
                return Err(LowerError {
                    message: "nested field assignment requires a struct receiver".to_string(),
                });
            }
        }
        let needs_writeback = !matches!(next_ty, m::MirType::ResilientHandle(_));
        self.lower_field_chain_assign(next_var.clone(), Some(next_ty), rest, op, value)?;
        if needs_writeback {
            match cur_ty {
                Some(m::MirType::ResilientHandle(sname)) => {
                    self.cur_stmts.push(m::Statement::ResilientLocalFieldSet {
                        self_ptr: m::Operand::Local(cur_var),
                        struct_name: sname,
                        field: first_field.clone(),
                        value: m::Operand::Local(next_var),
                    });
                }
                Some(m::MirType::FrozenStruct(_)) => {
                    self.cur_stmts.push(m::Statement::FrozenFieldSet {
                        dst_struct: cur_var,
                        field: first_field.clone(),
                        value: m::Operand::Local(next_var),
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn lower_assign(
        &mut self,
        op: a::AssignOp,
        target: &a::Expr,
        value: &a::Expr,
    ) -> Result<(), LowerError> {
        match &target.kind {
            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                let name = self.resolve_var_name(&segments[0].name);
                let target_ty = self.var_types.get(&name).cloned();
                let (rhs_op, rhs_ty) = self.lower_expr(value, target_ty.as_ref())?;
                let ty = target_ty.unwrap_or(rhs_ty);
                let final_rval = match Self::assign_op_to_binop(op) {
                    None => m::Rvalue::Use(rhs_op),
                    Some(mop) => m::Rvalue::Binary {
                        op: mop,
                        lhs: m::Operand::Local(name.clone()),
                        rhs: rhs_op,
                    },
                };
                let dst = self.declare_local(&name, ty);
                self.cur_stmts.push(m::Statement::Assign {
                    dst,
                    rvalue: final_rval,
                });
                Ok(())
            }
            a::ExprKind::Field { .. } => {
                let mut field_chain = Vec::new();
                let mut cur = target;
                while let a::ExprKind::Field { receiver, field } = &cur.kind {
                    field_chain.push(field.name.clone());
                    cur = receiver;
                }
                field_chain.reverse();
                let root_var = match &cur.kind {
                    a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                        self.resolve_var_name(&segments[0].name)
                    }
                    _ => {
                        return Err(LowerError {
                            message: "field assignment requires a local or parameter struct root"
                                .to_string(),
                        });
                    }
                };
                let root_ty = self.var_types.get(&root_var).cloned();
                self.lower_field_chain_assign(root_var, root_ty, &field_chain, op, value)
            }
            a::ExprKind::Index { receiver, index } => {
                if let a::ExprKind::Field {
                    receiver: srecv,
                    field,
                } = &receiver.kind
                    && let a::ExprKind::Path { segments, .. } = &srecv.kind
                    && segments.len() == 1
                {
                    let struct_var = self.resolve_var_name(&segments[0].name);
                    let elem_ty = match self.var_types.get(&struct_var) {
                        Some(
                            m::MirType::FrozenStruct(sname) | m::MirType::ResilientHandle(sname),
                        ) => self
                            .struct_fields
                            .get(sname)
                            .and_then(|fs| fs.iter().find(|(n, _)| n == &field.name))
                            .and_then(|(_, ft)| match ft {
                                m::MirType::Array { elem, .. } => Some((**elem).clone()),
                                _ => None,
                            }),
                        _ => None,
                    };
                    let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
                    let (rhs_op, rhs_ty) = self.lower_expr(value, elem_ty.as_ref())?;
                    let ety = elem_ty.unwrap_or(rhs_ty);
                    let final_val = if let Some(mop) = Self::assign_op_to_binop(op) {
                        let cur_tmp = self.fresh_tmp(ety.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: cur_tmp.clone(),
                            rvalue: m::Rvalue::FrozenFieldIndexGet {
                                target: m::Operand::Local(struct_var.clone()),
                                field: field.name.clone(),
                                index: idx_op.clone(),
                            },
                        });
                        let res_tmp = self.fresh_tmp(ety.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: res_tmp.clone(),
                            rvalue: m::Rvalue::Binary {
                                op: mop,
                                lhs: m::Operand::Local(cur_tmp),
                                rhs: rhs_op,
                            },
                        });
                        m::Operand::Local(res_tmp)
                    } else {
                        if self.type_needs_drop(&ety) {
                            let old_tmp = self.fresh_tmp(ety.clone());
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: old_tmp.clone(),
                                rvalue: m::Rvalue::FrozenFieldIndexGet {
                                    target: m::Operand::Local(struct_var.clone()),
                                    field: field.name.clone(),
                                    index: idx_op.clone(),
                                },
                            });
                            self.emit_drop_value(m::Operand::Local(old_tmp), &ety);
                        }
                        rhs_op
                    };
                    self.cur_stmts.push(m::Statement::FrozenFieldIndexSet {
                        dst_struct: struct_var,
                        field: field.name.clone(),
                        index: idx_op,
                        value: final_val,
                    });
                    if op == a::AssignOp::Assign && self.type_needs_drop(&ety) {
                        self.mark_expr_moved(value);
                    }
                    Ok(())
                } else if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                {
                    let arr_var = self.resolve_var_name(&segments[0].name);
                    let (is_slice, elem_ty) = match self.var_types.get(&arr_var) {
                        Some(m::MirType::Array { elem, .. }) => (false, Some((**elem).clone())),
                        Some(m::MirType::Slice(elem)) => (true, Some((**elem).clone())),
                        _ => (false, None),
                    };
                    let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
                    let (rhs_op, rhs_ty) = self.lower_expr(value, elem_ty.as_ref())?;
                    let ety = elem_ty.unwrap_or(rhs_ty);
                    let final_val = if let Some(mop) = Self::assign_op_to_binop(op) {
                        let cur_tmp = self.fresh_tmp(ety.clone());
                        let get_rval = if is_slice {
                            m::Rvalue::SliceIndex {
                                slice: m::Operand::Local(arr_var.clone()),
                                index: idx_op.clone(),
                            }
                        } else {
                            m::Rvalue::ArrayGet {
                                array: m::Operand::Local(arr_var.clone()),
                                index: idx_op.clone(),
                            }
                        };
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: cur_tmp.clone(),
                            rvalue: get_rval,
                        });
                        let res_tmp = self.fresh_tmp(ety.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: res_tmp.clone(),
                            rvalue: m::Rvalue::Binary {
                                op: mop,
                                lhs: m::Operand::Local(cur_tmp),
                                rhs: rhs_op,
                            },
                        });
                        m::Operand::Local(res_tmp)
                    } else {
                        if self.type_needs_drop(&ety) {
                            let old_tmp = self.fresh_tmp(ety.clone());
                            let get_rval = if is_slice {
                                m::Rvalue::SliceIndex {
                                    slice: m::Operand::Local(arr_var.clone()),
                                    index: idx_op.clone(),
                                }
                            } else {
                                m::Rvalue::ArrayGet {
                                    array: m::Operand::Local(arr_var.clone()),
                                    index: idx_op.clone(),
                                }
                            };
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: old_tmp.clone(),
                                rvalue: get_rval,
                            });
                            self.emit_drop_value(m::Operand::Local(old_tmp), &ety);
                        }
                        rhs_op
                    };
                    if is_slice {
                        self.cur_stmts.push(m::Statement::SliceSet {
                            dst_slice: arr_var,
                            index: idx_op,
                            value: final_val,
                        });
                    } else {
                        self.cur_stmts.push(m::Statement::ArraySet {
                            dst_array: arr_var,
                            index: idx_op,
                            value: final_val,
                        });
                    }
                    if op == a::AssignOp::Assign && self.type_needs_drop(&ety) {
                        self.mark_expr_moved(value);
                    }
                    Ok(())
                } else {
                    Err(LowerError {
                        message: "unsupported indexed assignment target in M1 MIR".to_string(),
                    })
                }
            }
            a::ExprKind::Call { callee, args } => {
                let callee_name = match &callee.kind {
                    a::ExprKind::Path { segments, .. } => {
                        segments.last().map(|s| s.name.clone()).unwrap_or_default()
                    }
                    _ => {
                        return Err(LowerError {
                            message: "indirect call assignment target not supported in M1 MIR"
                                .to_string(),
                        });
                    }
                };
                let param_hints = self.fn_param_types.get(&callee_name).cloned();
                let mut margs = Vec::with_capacity(args.len());
                for (idx, arg) in args.iter().enumerate() {
                    let phint = param_hints.as_ref().and_then(|ps| ps.get(idx));
                    margs.push(self.lower_expr(&arg.expr, phint)?.0);
                    if arg.mode == a::ArgMode::Sink {
                        self.mark_expr_moved(&arg.expr);
                    }
                }
                let call_ret_ty = self
                    .fn_sigs
                    .get(&callee_name)
                    .cloned()
                    .unwrap_or_else(|| m::MirType::MutPtr(Box::new(m::MirType::I64)));
                let elem_ty = match &call_ret_ty {
                    m::MirType::MutPtr(inner) => (**inner).clone(),
                    other => other.clone(),
                };
                let ptr_tmp = self.fresh_tmp(call_ret_ty);
                let target_fn = self.call_target_for(callee_name);
                self.cur_stmts.push(m::Statement::Assign {
                    dst: ptr_tmp.clone(),
                    rvalue: m::Rvalue::Call {
                        target: target_fn,
                        args: margs,
                    },
                });
                let (rhs_op, _) = self.lower_expr(value, Some(&elem_ty))?;
                let final_val = if let Some(mop) = Self::assign_op_to_binop(op) {
                    let cur_tmp = self.fresh_tmp(elem_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: cur_tmp.clone(),
                        rvalue: m::Rvalue::DerefPtr(m::Operand::Local(ptr_tmp.clone())),
                    });
                    let res_tmp = self.fresh_tmp(elem_ty);
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Binary {
                            op: mop,
                            lhs: m::Operand::Local(cur_tmp),
                            rhs: rhs_op,
                        },
                    });
                    m::Operand::Local(res_tmp)
                } else {
                    rhs_op
                };
                self.cur_stmts.push(m::Statement::PtrStore {
                    ptr: m::Operand::Local(ptr_tmp),
                    value: final_val,
                });
                Ok(())
            }
            _ => Err(LowerError {
                message: "unsupported assignment target in M1 MIR".to_string(),
            }),
        }
    }

    fn maybe_coerce_dyn(
        &mut self,
        op: m::Operand,
        ty: m::MirType,
        hint: Option<&m::MirType>,
    ) -> (m::Operand, m::MirType) {
        if let Some(m::MirType::DynInterface(iface_name)) = hint {
            let conc_name = match &ty {
                m::MirType::FrozenStruct(s)
                | m::MirType::Enum(s)
                | m::MirType::ResilientHandle(s) => Some(s.clone()),
                _ => None,
            };
            if let Some(concrete_type) = conc_name
                && self
                    .impl_pairs
                    .contains(&(iface_name.clone(), concrete_type.clone()))
            {
                let data_local = match op {
                    m::Operand::Local(l) => l,
                    other => {
                        let tmp = self.fresh_tmp(ty);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: tmp.clone(),
                            rvalue: m::Rvalue::Use(other),
                        });
                        tmp
                    }
                };
                let dyn_ty = m::MirType::DynInterface(iface_name.clone());
                let dst = self.fresh_tmp(dyn_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::MakeDynObject {
                        interface_name: iface_name.clone(),
                        concrete_type,
                        data_local,
                    },
                });
                return (m::Operand::Local(dst), dyn_ty);
            }
        }
        if let Some(m::MirType::Slice(hint_elem)) = hint
            && let m::MirType::Array { elem, len } = &ty
            && elem == hint_elem
            && let m::Operand::Local(array_local) = &op
        {
            let slice_ty = m::MirType::Slice(elem.clone());
            let dst = self.fresh_tmp(slice_ty.clone());
            self.cur_stmts.push(m::Statement::Assign {
                dst: dst.clone(),
                rvalue: m::Rvalue::MakeSlice {
                    array_local: array_local.clone(),
                    elem_ty: (**elem).clone(),
                    len: m::Operand::Const(m::ConstValue::Usize(*len)),
                },
            });
            return (m::Operand::Local(dst), slice_ty);
        }
        (op, ty)
    }

    fn lower_expr(
        &mut self,
        expr: &a::Expr,
        hint: Option<&m::MirType>,
    ) -> Result<(m::Operand, m::MirType), LowerError> {
        let (op, ty) = self.lower_expr_inner(expr, hint)?;
        Ok(self.maybe_coerce_dyn(op, ty, hint))
    }

    fn lower_expr_inner(
        &mut self,
        expr: &a::Expr,
        hint: Option<&m::MirType>,
    ) -> Result<(m::Operand, m::MirType), LowerError> {
        match &expr.kind {
            a::ExprKind::Literal(lit) => match lit {
                a::Literal::Bool(b) => {
                    Ok((m::Operand::Const(m::ConstValue::Bool(*b)), m::MirType::Bool))
                }
                a::Literal::Int(raw) => {
                    let v = parse_int_lit(raw).unwrap_or(0);
                    let ty = hint.cloned().unwrap_or(m::MirType::I64);
                    let cv = match ty {
                        m::MirType::I8 => m::ConstValue::I8(v as i8),
                        m::MirType::U8 => m::ConstValue::U8(v as u8),
                        m::MirType::I16 => m::ConstValue::I16(v as i16),
                        m::MirType::U16 => m::ConstValue::U16(v as u16),
                        m::MirType::I32 => m::ConstValue::I32(v as i32),
                        m::MirType::U32 => m::ConstValue::U32(v as u32),
                        m::MirType::U64 => m::ConstValue::U64(v as u64),
                        m::MirType::Usize => m::ConstValue::Usize(v as usize),
                        _ => m::ConstValue::I64(v as i64),
                    };
                    let final_ty = match cv {
                        m::ConstValue::I8(_) => m::MirType::I8,
                        m::ConstValue::U8(_) => m::MirType::U8,
                        m::ConstValue::I16(_) => m::MirType::I16,
                        m::ConstValue::U16(_) => m::MirType::U16,
                        m::ConstValue::I32(_) => m::MirType::I32,
                        m::ConstValue::U32(_) => m::MirType::U32,
                        m::ConstValue::U64(_) => m::MirType::U64,
                        m::ConstValue::Usize(_) => m::MirType::Usize,
                        _ => m::MirType::I64,
                    };
                    Ok((m::Operand::Const(cv), final_ty))
                }
                a::Literal::Float(raw) => {
                    let f: f64 = raw.replace('_', "").parse().unwrap_or(0.0);
                    if matches!(hint, Some(m::MirType::F32)) {
                        Ok((
                            m::Operand::Const(m::ConstValue::F32(f as f32)),
                            m::MirType::F32,
                        ))
                    } else {
                        Ok((m::Operand::Const(m::ConstValue::F64(f)), m::MirType::F64))
                    }
                }
                a::Literal::String(s) => Ok((
                    m::Operand::Const(m::ConstValue::Str(s.clone())),
                    m::MirType::Str,
                )),
                a::Literal::Char(c) => {
                    let v = *c as i128;
                    let ty = hint.cloned().unwrap_or(m::MirType::I32);
                    let cv = int_to_mir_const(v, &ty);
                    Ok((m::Operand::Const(cv), ty))
                }
            },
            a::ExprKind::Path { segments, .. } if segments.len() == 2 => {
                let enum_name = &segments[0].name;
                let variant_name = &segments[1].name;
                if let Some(edef) = self.enum_defs.get(enum_name)
                    && let Some(vdef) = edef.variants.iter().find(|v| &v.name == variant_name)
                {
                    let ety = m::MirType::Enum(enum_name.clone());
                    let dst = self.fresh_tmp(ety.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::EnumConstruct {
                            enum_name: enum_name.clone(),
                            variant: variant_name.clone(),
                            tag: vdef.tag,
                            payload: Vec::new(),
                        },
                    });
                    return Ok((m::Operand::Local(dst), ety));
                }
                Err(LowerError {
                    message: format!("unresolved qualified path `{enum_name}.{variant_name}`"),
                })
            }
            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                let raw_name = &segments[0].name;
                let name = self.resolve_var_name(raw_name);
                if !self.var_types.contains_key(&name)
                    && let Some((cty, cval)) = self.catalog.consts.get(raw_name)
                {
                    return Ok((m::Operand::Const(cval.clone()), cty.clone()));
                }
                if !self.var_types.contains_key(&name)
                    && (self.fn_sigs.contains_key(raw_name) || self.extern_c_fns.contains(raw_name))
                {
                    let dst = self.fresh_tmp(m::MirType::Ptr);
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::FnAddr(raw_name.clone()),
                    });
                    return Ok((m::Operand::Local(dst), m::MirType::Ptr));
                }
                let ty = self
                    .var_types
                    .get(&name)
                    .cloned()
                    .unwrap_or(m::MirType::I64);
                Ok((m::Operand::Local(name), ty))
            }
            a::ExprKind::Unary { op, expr: inner } => {
                if matches!(op, a::UnaryOp::Neg)
                    && let a::ExprKind::Literal(a::Literal::Int(s)) = &inner.kind
                {
                    let v = -parse_int_lit(s).unwrap_or(0);
                    let ty = hint.cloned().unwrap_or_else(|| {
                        if i32::try_from(v).is_ok() {
                            m::MirType::I32
                        } else {
                            m::MirType::I64
                        }
                    });
                    return Ok((m::Operand::Const(int_to_mir_const(v, &ty)), ty));
                }
                let (inner_op, inner_ty) = self.lower_expr(inner, hint)?;
                let mop = match op {
                    a::UnaryOp::Neg => m::UnaryOp::Neg,
                    a::UnaryOp::Not | a::UnaryOp::BitNot => m::UnaryOp::Not,
                    a::UnaryOp::Deref => return Ok((inner_op, inner_ty)),
                };
                let dst = self.fresh_tmp(inner_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::Unary {
                        op: mop,
                        operand: inner_op,
                    },
                });
                Ok((m::Operand::Local(dst), inner_ty))
            }
            a::ExprKind::Binary { op, lhs, rhs } => {
                if matches!(op, a::BinaryOp::And) {
                    let res_tmp = self.fresh_tmp(m::MirType::Bool);
                    let (lhs_op, _) = self.lower_expr(lhs, Some(&m::MirType::Bool))?;
                    let eval_rhs_bb = self.fresh_bb("and_rhs");
                    let false_bb = self.fresh_bb("and_false");
                    let join_bb = self.fresh_bb("and_join");
                    self.finish_block(
                        m::Terminator::Branch {
                            cond: lhs_op,
                            then_bb: eval_rhs_bb.clone(),
                            else_bb: false_bb.clone(),
                        },
                        eval_rhs_bb,
                    );
                    let (rhs_op, _) = self.lower_expr(rhs, Some(&m::MirType::Bool))?;
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Use(rhs_op),
                    });
                    self.finish_block(m::Terminator::Goto(join_bb.clone()), false_bb);
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Use(m::Operand::Const(m::ConstValue::Bool(false))),
                    });
                    self.finish_block(m::Terminator::Goto(join_bb.clone()), join_bb);
                    return Ok((m::Operand::Local(res_tmp), m::MirType::Bool));
                }
                if matches!(op, a::BinaryOp::Or) {
                    let res_tmp = self.fresh_tmp(m::MirType::Bool);
                    let (lhs_op, _) = self.lower_expr(lhs, Some(&m::MirType::Bool))?;
                    let true_bb = self.fresh_bb("or_true");
                    let eval_rhs_bb = self.fresh_bb("or_rhs");
                    let join_bb = self.fresh_bb("or_join");
                    self.finish_block(
                        m::Terminator::Branch {
                            cond: lhs_op,
                            then_bb: true_bb.clone(),
                            else_bb: eval_rhs_bb.clone(),
                        },
                        true_bb,
                    );
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Use(m::Operand::Const(m::ConstValue::Bool(true))),
                    });
                    self.finish_block(m::Terminator::Goto(join_bb.clone()), eval_rhs_bb);
                    let (rhs_op, _) = self.lower_expr(rhs, Some(&m::MirType::Bool))?;
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: res_tmp.clone(),
                        rvalue: m::Rvalue::Use(rhs_op),
                    });
                    self.finish_block(m::Terminator::Goto(join_bb.clone()), join_bb);
                    return Ok((m::Operand::Local(res_tmp), m::MirType::Bool));
                }
                let is_cmp = matches!(
                    op,
                    a::BinaryOp::Eq
                        | a::BinaryOp::Ne
                        | a::BinaryOp::Lt
                        | a::BinaryOp::Le
                        | a::BinaryOp::Gt
                        | a::BinaryOp::Ge
                );
                let operand_hint = if is_cmp { None } else { hint };
                let (lhs_op, lhs_ty) = self.lower_expr(lhs, operand_hint)?;
                let (rhs_op, _) = self.lower_expr(rhs, Some(&lhs_ty))?;
                let mop = match op {
                    a::BinaryOp::Add => m::BinOp::Add,
                    a::BinaryOp::Sub => m::BinOp::Sub,
                    a::BinaryOp::Mul => m::BinOp::Mul,
                    a::BinaryOp::Div => m::BinOp::Div,
                    a::BinaryOp::Rem => m::BinOp::Rem,
                    a::BinaryOp::Eq => m::BinOp::Eq,
                    a::BinaryOp::Ne => m::BinOp::Ne,
                    a::BinaryOp::Lt => m::BinOp::Lt,
                    a::BinaryOp::Le => m::BinOp::Le,
                    a::BinaryOp::Gt => m::BinOp::Gt,
                    a::BinaryOp::Ge => m::BinOp::Ge,
                    a::BinaryOp::And => m::BinOp::And,
                    a::BinaryOp::Or => m::BinOp::Or,
                    a::BinaryOp::BitAnd => m::BinOp::BitAnd,
                    a::BinaryOp::BitOr => m::BinOp::BitOr,
                    a::BinaryOp::BitXor => m::BinOp::BitXor,
                    a::BinaryOp::Shl => m::BinOp::Shl,
                    a::BinaryOp::Shr => m::BinOp::Shr,
                };
                let res_ty = if is_cmp || matches!(op, a::BinaryOp::And | a::BinaryOp::Or) {
                    m::MirType::Bool
                } else {
                    lhs_ty
                };
                let dst = self.fresh_tmp(res_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::Binary {
                        op: mop,
                        lhs: lhs_op,
                        rhs: rhs_op,
                    },
                });
                Ok((m::Operand::Local(dst), res_ty))
            }
            a::ExprKind::StructLit { path, fields, .. } => {
                if path.len() == 2 && self.enum_defs.contains_key(&path[0].name) {
                    let enum_name = path[0].name.clone();
                    let variant_name = path[1].name.clone();
                    let vdef = self.enum_defs[&enum_name]
                        .variants
                        .iter()
                        .find(|v| v.name == variant_name)
                        .cloned()
                        .ok_or_else(|| LowerError {
                            message: format!("unknown variant `{enum_name}.{variant_name}`"),
                        })?;
                    let mut payload = Vec::with_capacity(fields.len());
                    for fi in fields {
                        let fhint = vdef
                            .payload
                            .iter()
                            .find(|(n, _)| n == &fi.name.name)
                            .map(|(_, t)| t.clone());
                        let val_op = match &fi.value {
                            Some(v) => self.lower_expr(v, fhint.as_ref())?.0,
                            None => m::Operand::Local(self.resolve_var_name(&fi.name.name)),
                        };
                        payload.push((fi.name.name.clone(), val_op));
                    }
                    let ety = m::MirType::Enum(enum_name.clone());
                    let dst = self.fresh_tmp(ety.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::EnumConstruct {
                            enum_name,
                            variant: variant_name,
                            tag: vdef.tag,
                            payload,
                        },
                    });
                    return Ok((m::Operand::Local(dst), ety));
                }
                let sname = if let Some(last) = path.last() {
                    last.name.clone()
                } else {
                    match hint {
                        Some(
                            m::MirType::FrozenStruct(name) | m::MirType::ResilientHandle(name),
                        ) => name.clone(),
                        _ => {
                            return Err(LowerError {
                                message: "cannot infer struct type for anonymous struct literal `.{ ... }`; add a type annotation".to_string(),
                            });
                        }
                    }
                };
                let mut mfields = Vec::new();
                for fi in fields {
                    let fhint = self
                        .struct_fields
                        .get(&sname)
                        .and_then(|fs| fs.iter().find(|(n, _)| n == &fi.name.name))
                        .map(|(_, t)| t.clone());
                    let val_op = match &fi.value {
                        Some(v) => {
                            let op = self.lower_expr(v, fhint.as_ref())?.0;
                            if fhint.as_ref().is_some_and(|t| self.type_needs_drop(t)) {
                                self.mark_expr_moved(v);
                            }
                            op
                        }
                        None => {
                            if fhint.as_ref().is_some_and(|t| self.type_needs_drop(t)) {
                                self.mark_local_moved(&fi.name.name);
                            }
                            m::Operand::Local(self.resolve_var_name(&fi.name.name))
                        }
                    };
                    mfields.push((fi.name.name.clone(), val_op));
                }
                if self.catalog.resilient_names.contains(&sname) {
                    let ty = m::MirType::ResilientHandle(sname.clone());
                    let dst = self.fresh_tmp(ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::ResilientAllocDefault {
                            struct_name: sname.clone(),
                        },
                    });
                    for (fname, val_op) in mfields {
                        self.cur_stmts.push(m::Statement::ResilientLocalFieldSet {
                            self_ptr: m::Operand::Local(dst.clone()),
                            struct_name: sname.clone(),
                            field: fname,
                            value: val_op,
                        });
                    }
                    return Ok((m::Operand::Local(dst), ty));
                }
                let ty = m::MirType::FrozenStruct(sname.clone());
                let dst = self.fresh_tmp(ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::FrozenStructInit {
                        struct_name: sname,
                        fields: mfields,
                    },
                });
                Ok((m::Operand::Local(dst), ty))
            }
            a::ExprKind::Index { receiver, index } => {
                if let a::ExprKind::Field {
                    receiver: srecv,
                    field,
                } = &receiver.kind
                {
                    let (recv_op, recv_ty) = self.lower_expr(srecv, None)?;
                    let elem_ty = match &recv_ty {
                        m::MirType::FrozenStruct(sname) | m::MirType::ResilientHandle(sname) => {
                            self.struct_fields
                                .get(sname)
                                .and_then(|fs| fs.iter().find(|(n, _)| n == &field.name))
                                .and_then(|(_, ft)| match ft {
                                    m::MirType::Array { elem, .. } => Some((**elem).clone()),
                                    _ => None,
                                })
                                .unwrap_or(m::MirType::F32)
                        }
                        _ => m::MirType::F32,
                    };
                    let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
                    let dst = self.fresh_tmp(elem_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::FrozenFieldIndexGet {
                            target: recv_op,
                            field: field.name.clone(),
                            index: idx_op,
                        },
                    });
                    Ok((m::Operand::Local(dst), elem_ty))
                } else {
                    let (arr_op, arr_ty) = self.lower_expr(receiver, None)?;
                    let (idx_op, _) = self.lower_expr(index, Some(&m::MirType::I64))?;
                    match arr_ty {
                        m::MirType::Slice(elem) => {
                            let elem_ty = *elem;
                            let dst = self.fresh_tmp(elem_ty.clone());
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: dst.clone(),
                                rvalue: m::Rvalue::SliceIndex {
                                    slice: arr_op,
                                    index: idx_op,
                                },
                            });
                            Ok((m::Operand::Local(dst), elem_ty))
                        }
                        other => {
                            let elem_ty = match other {
                                m::MirType::Array { elem, .. } => *elem,
                                _ => m::MirType::I64,
                            };
                            let dst = self.fresh_tmp(elem_ty.clone());
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: dst.clone(),
                                rvalue: m::Rvalue::ArrayGet {
                                    array: arr_op,
                                    index: idx_op,
                                },
                            });
                            Ok((m::Operand::Local(dst), elem_ty))
                        }
                    }
                }
            }
            a::ExprKind::Field { receiver, field } => {
                // Enum unit variant construction: `EnumName.Variant`
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && let Some(edef) = self.enum_defs.get(&segments[0].name)
                {
                    let enum_name = segments[0].name.clone();
                    let variant_name = field.name.clone();
                    let vdef = edef
                        .variants
                        .iter()
                        .find(|v| v.name == variant_name)
                        .cloned()
                        .ok_or_else(|| LowerError {
                            message: format!("unknown variant `{enum_name}.{variant_name}`"),
                        })?;
                    let ety = m::MirType::Enum(enum_name.clone());
                    let dst = self.fresh_tmp(ety.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::EnumConstruct {
                            enum_name,
                            variant: variant_name,
                            tag: vdef.tag,
                            payload: Vec::new(),
                        },
                    });
                    return Ok((m::Operand::Local(dst), ety));
                }

                // Inside an `impl Interface for Concrete` witness method, `self` is `void *` (`Ptr`).
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && segments[0].name == "self"
                    && let Some(conc_struct) = self.witness_self_struct.clone()
                {
                    let field_ty = self
                        .struct_fields
                        .get(&conc_struct)
                        .and_then(|fs| fs.iter().find(|(n, _)| n == &field.name))
                        .map(|(_, t)| t.clone())
                        .unwrap_or(m::MirType::I64);
                    let dst = self.fresh_tmp(field_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::PtrDerefFrozenField {
                            ptr: m::Operand::Local("self".to_string()),
                            struct_name: conc_struct,
                            field: field.name.clone(),
                        },
                    });
                    return Ok((m::Operand::Local(dst), field_ty));
                }

                let (recv_op, recv_ty) = self.lower_expr(receiver, None)?;
                if field.name == "len" {
                    match &recv_ty {
                        m::MirType::Slice(_) => {
                            let dst = self.fresh_tmp(m::MirType::Usize);
                            self.cur_stmts.push(m::Statement::Assign {
                                dst: dst.clone(),
                                rvalue: m::Rvalue::SliceLen(recv_op),
                            });
                            return Ok((m::Operand::Local(dst), m::MirType::Usize));
                        }
                        m::MirType::Array { len, .. } => {
                            let (cv, ty) = match hint {
                                Some(m::MirType::I64) => {
                                    (m::ConstValue::I64(*len as i64), m::MirType::I64)
                                }
                                _ => (m::ConstValue::Usize(*len), m::MirType::Usize),
                            };
                            return Ok((m::Operand::Const(cv), ty));
                        }
                        _ => {}
                    }
                }
                if let m::MirType::ResilientHandle(sname) = &recv_ty {
                    let field_ty = self
                        .struct_fields
                        .get(sname)
                        .and_then(|fs| fs.iter().find(|(n, _)| n == &field.name))
                        .map(|(_, t)| t.clone())
                        .unwrap_or(m::MirType::I64);
                    let dst = self.fresh_tmp(field_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::ResilientLocalFieldGet {
                            self_ptr: recv_op,
                            struct_name: sname.clone(),
                            field: field.name.clone(),
                        },
                    });
                    return Ok((m::Operand::Local(dst), field_ty));
                }
                let field_ty = match &recv_ty {
                    m::MirType::FrozenStruct(sname) => self
                        .struct_fields
                        .get(sname)
                        .and_then(|fs| fs.iter().find(|(n, _)| n == &field.name))
                        .map(|(_, t)| t.clone())
                        .unwrap_or(m::MirType::I64),
                    _ => m::MirType::I64,
                };
                let dst = self.fresh_tmp(field_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::FrozenFieldGet {
                        target: recv_op,
                        field: field.name.clone(),
                    },
                });
                Ok((m::Operand::Local(dst), field_ty))
            }
            a::ExprKind::Call { callee, args } => {
                // Enum tuple variant construction: `EnumName::Variant(a0, a1, ...)`
                if let a::ExprKind::Path { segments, .. } = &callee.kind
                    && segments.len() == 2
                    && self.enum_defs.contains_key(&segments[0].name)
                {
                    let enum_name = segments[0].name.clone();
                    let variant_name = segments[1].name.clone();
                    let vdef = self.enum_defs[&enum_name]
                        .variants
                        .iter()
                        .find(|v| v.name == variant_name)
                        .cloned()
                        .ok_or_else(|| LowerError {
                            message: format!("unknown variant `{enum_name}.{variant_name}`"),
                        })?;
                    let mut payload = Vec::with_capacity(args.len());
                    for (idx, arg) in args.iter().enumerate() {
                        let (fname, fty) =
                            vdef.payload.get(idx).cloned().ok_or_else(|| LowerError {
                                message: format!(
                                    "too many payload arguments for `{enum_name}.{variant_name}`"
                                ),
                            })?;
                        let (op, _) = self.lower_expr(&arg.expr, Some(&fty))?;
                        payload.push((fname, op));
                    }
                    let ety = m::MirType::Enum(enum_name.clone());
                    let dst = self.fresh_tmp(ety.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::EnumConstruct {
                            enum_name,
                            variant: variant_name,
                            tag: vdef.tag,
                            payload,
                        },
                    });
                    return Ok((m::Operand::Local(dst), ety));
                }

                let callee_name = match &callee.kind {
                    a::ExprKind::Path { segments, .. } => {
                        segments.last().map(|s| s.name.clone()).unwrap_or_default()
                    }
                    _ => {
                        return Err(LowerError {
                            message: "indirect call not supported in M1 MIR".to_string(),
                        });
                    }
                };
                let param_hints = self.fn_param_types.get(&callee_name).cloned();
                let (margs, writebacks) = self.lower_call_args(args, param_hints.as_deref())?;
                let ret_ty = self
                    .fn_sigs
                    .get(&callee_name)
                    .cloned()
                    .unwrap_or(m::MirType::I64);
                let dst = self.fresh_tmp(ret_ty.clone());
                let target = self.call_target_for(callee_name);
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::Call {
                        target,
                        args: margs,
                    },
                });
                self.emit_inout_writebacks(writebacks)?;
                if let m::MirType::MutPtr(inner) = ret_ty {
                    let val_tmp = self.fresh_tmp((*inner).clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: val_tmp.clone(),
                        rvalue: m::Rvalue::DerefPtr(m::Operand::Local(dst)),
                    });
                    return Ok((m::Operand::Local(val_tmp), *inner));
                }
                Ok((m::Operand::Local(dst), ret_ty))
            }
            a::ExprKind::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                // Enum tuple variant construction: `EnumName.Variant(a0, a1, ...)`
                if let a::ExprKind::Path { segments, .. } = &receiver.kind
                    && segments.len() == 1
                    && self.enum_defs.contains_key(&segments[0].name)
                {
                    let enum_name = segments[0].name.clone();
                    let variant_name = method.name.clone();
                    let vdef = self.enum_defs[&enum_name]
                        .variants
                        .iter()
                        .find(|v| v.name == variant_name)
                        .cloned()
                        .ok_or_else(|| LowerError {
                            message: format!("unknown variant `{enum_name}.{variant_name}`"),
                        })?;
                    let mut payload = Vec::with_capacity(args.len());
                    for (idx, arg) in args.iter().enumerate() {
                        let (fname, fty) =
                            vdef.payload.get(idx).cloned().ok_or_else(|| LowerError {
                                message: format!(
                                    "too many payload arguments for `{enum_name}.{variant_name}`"
                                ),
                            })?;
                        let (op, _) = self.lower_expr(&arg.expr, Some(&fty))?;
                        payload.push((fname, op));
                    }
                    let ety = m::MirType::Enum(enum_name.clone());
                    let dst = self.fresh_tmp(ety.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::EnumConstruct {
                            enum_name,
                            variant: variant_name,
                            tag: vdef.tag,
                            payload,
                        },
                    });
                    return Ok((m::Operand::Local(dst), ety));
                }

                let (mut recv_op, mut recv_ty) = self.lower_expr(receiver, None)?;
                // If called on a concrete type that implements an interface with this method,
                // coerce to a dynamic witness object and dispatch through it.
                if let m::MirType::FrozenStruct(ref conc) | m::MirType::Enum(ref conc) = recv_ty
                    && let Some((iface_name, _)) = self
                        .impl_pairs
                        .iter()
                        .find(|(iname, cname)| {
                            cname == conc
                                && self.interface_defs.get(iname).is_some_and(|d| {
                                    d.methods.iter().any(|m| m.name == method.name)
                                })
                        })
                        .cloned()
                {
                    let dyn_hint = m::MirType::DynInterface(iface_name);
                    let coerced = self.maybe_coerce_dyn(recv_op, recv_ty, Some(&dyn_hint));
                    recv_op = coerced.0;
                    recv_ty = coerced.1;
                }

                if let m::MirType::DynInterface(iface_name) = recv_ty {
                    let mdef = self
                        .interface_defs
                        .get(&iface_name)
                        .and_then(|d| d.methods.iter().find(|m| m.name == method.name))
                        .cloned()
                        .ok_or_else(|| LowerError {
                            message: format!(
                                "interface `{iface_name}` has no method `{}`",
                                method.name
                            ),
                        })?;
                    let (margs, writebacks) = self.lower_call_args(args, Some(&mdef.params))?;
                    if mdef.ret_ty == m::MirType::Unit {
                        self.cur_stmts.push(m::Statement::DynCallVoid {
                            receiver: recv_op,
                            interface_name: iface_name,
                            method: method.name.clone(),
                            args: margs,
                        });
                        self.emit_inout_writebacks(writebacks)?;
                        return Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit));
                    }
                    let dst = self.fresh_tmp(mdef.ret_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::DynCall {
                            receiver: recv_op,
                            interface_name: iface_name,
                            method: method.name.clone(),
                            args: margs,
                        },
                    });
                    self.emit_inout_writebacks(writebacks)?;
                    return Ok((m::Operand::Local(dst), mdef.ret_ty));
                }
                Err(LowerError {
                    message: format!(
                        "method call `.{}()` on `{recv_ty:?}` not supported in M1 MIR",
                        method.name
                    ),
                })
            }
            a::ExprKind::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => self.lower_if_expr(cond, then_branch, else_branch.as_deref(), hint),
            a::ExprKind::Match { scrutinee, arms } => self.lower_match_expr(scrutinee, arms, hint),
            a::ExprKind::Try { expr: inner } => {
                let (res_op, res_ty) = self.lower_expr(inner, None)?;
                let (inner_ok, inner_err) = match res_ty {
                    m::MirType::Result { ok, err } => (*ok, *err),
                    other => {
                        return Err(LowerError {
                            message: format!("`?` requires a Result type, found `{other:?}`"),
                        });
                    }
                };
                let (fn_ok, fn_err) = match self.ret_ty.clone() {
                    m::MirType::Result { ok, err } => (*ok, *err),
                    other => {
                        return Err(LowerError {
                            message: format!(
                                "`?` used inside non-fallible function returning `{other:?}`"
                            ),
                        });
                    }
                };
                let is_ok = self.fresh_tmp(m::MirType::Bool);
                self.cur_stmts.push(m::Statement::Assign {
                    dst: is_ok.clone(),
                    rvalue: m::Rvalue::ResultIsOk(res_op.clone()),
                });
                let ok_bb = self.fresh_bb("try_ok");
                let err_bb = self.fresh_bb("try_err");
                self.finish_block(
                    m::Terminator::Branch {
                        cond: m::Operand::Local(is_ok),
                        then_bb: ok_bb.clone(),
                        else_bb: err_bb.clone(),
                    },
                    err_bb,
                );
                // Early return on Err.
                let err_val = self.fresh_tmp(inner_err);
                self.cur_stmts.push(m::Statement::Assign {
                    dst: err_val.clone(),
                    rvalue: m::Rvalue::ResultUnwrapErr(res_op.clone()),
                });
                let ret_err = self.fresh_tmp(self.ret_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: ret_err.clone(),
                    rvalue: m::Rvalue::ResultErr {
                        ok_ty: fn_ok,
                        err_ty: fn_err,
                        value: m::Operand::Local(err_val),
                    },
                });
                self.emit_scheduled_drops(None);
                self.finish_block(
                    m::Terminator::Return(Some(m::Operand::Local(ret_err))),
                    ok_bb,
                );
                // Unwrap Ok.
                let ok_val = self.fresh_tmp(inner_ok.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: ok_val.clone(),
                    rvalue: m::Rvalue::ResultUnwrapOk(res_op),
                });
                Ok((m::Operand::Local(ok_val), inner_ok))
            }
            a::ExprKind::Catch {
                expr: inner,
                err_binding,
                handler,
            } => {
                let (res_op, res_ty) = self.lower_expr(inner, None)?;
                let (inner_ok, inner_err) = match res_ty {
                    m::MirType::Result { ok, err } => (*ok, *err),
                    other => {
                        return Err(LowerError {
                            message: format!("`catch` requires a Result type, found `{other:?}`"),
                        });
                    }
                };
                let out_tmp = self.fresh_tmp(inner_ok.clone());
                let is_ok = self.fresh_tmp(m::MirType::Bool);
                self.cur_stmts.push(m::Statement::Assign {
                    dst: is_ok.clone(),
                    rvalue: m::Rvalue::ResultIsOk(res_op.clone()),
                });
                let ok_bb = self.fresh_bb("catch_ok");
                let err_bb = self.fresh_bb("catch_err");
                let join_bb = self.fresh_bb("catch_join");
                self.finish_block(
                    m::Terminator::Branch {
                        cond: m::Operand::Local(is_ok),
                        then_bb: ok_bb.clone(),
                        else_bb: err_bb.clone(),
                    },
                    ok_bb,
                );
                // Ok branch.
                self.cur_stmts.push(m::Statement::Assign {
                    dst: out_tmp.clone(),
                    rvalue: m::Rvalue::ResultUnwrapOk(res_op.clone()),
                });
                self.finish_block(m::Terminator::Goto(join_bb.clone()), err_bb);
                // Err branch.
                let saved_aliases = self.local_aliases.clone();
                if let Some(eb) = err_binding
                    && eb.name != "_"
                    && expr_references_var(handler, &eb.name)
                {
                    let eb_dst = self.declare_local(&eb.name, inner_err);
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: eb_dst,
                        rvalue: m::Rvalue::ResultUnwrapErr(res_op),
                    });
                }
                let (fb_op, fb_ty) = self.lower_expr(handler, Some(&inner_ok))?;
                self.local_aliases = saved_aliases;
                if !self.cur_label.starts_with("after_")
                    && !(fb_ty == m::MirType::Unit && inner_ok != m::MirType::Unit)
                    && inner_ok != m::MirType::Unit
                {
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: out_tmp.clone(),
                        rvalue: m::Rvalue::Use(fb_op),
                    });
                }
                self.finish_block(m::Terminator::Goto(join_bb.clone()), join_bb);
                Ok((m::Operand::Local(out_tmp), inner_ok))
            }
            a::ExprKind::ArrayLit(elems) => {
                let (elem_hint, expected_len) = match hint {
                    Some(m::MirType::Array { elem, len }) => (Some(elem.as_ref()), Some(*len)),
                    Some(m::MirType::Slice(elem)) => (Some(elem.as_ref()), None),
                    _ => (None, None),
                };
                if let Some(exp) = expected_len
                    && elems.len() != exp
                {
                    return Err(LowerError {
                        message: format!(
                            "array literal length mismatch: expected `{exp}` elements, found `{}`",
                            elems.len()
                        ),
                    });
                }
                let mut ops = Vec::with_capacity(elems.len());
                let mut inferred_elem = elem_hint.cloned();
                for e in elems {
                    let (op, ety) = self.lower_expr(e, inferred_elem.as_ref())?;
                    if inferred_elem.is_none() {
                        inferred_elem = Some(ety);
                    }
                    ops.push(op);
                }
                let elem_ty = inferred_elem.unwrap_or(m::MirType::I64);
                let arr_ty = m::MirType::Array {
                    elem: Box::new(elem_ty),
                    len: elems.len(),
                };
                let dst = self.fresh_tmp(arr_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::ArrayLit(ops),
                });
                Ok((m::Operand::Local(dst), arr_ty))
            }
            a::ExprKind::ArrayRepeat { value, count } => {
                let n = match &count.kind {
                    a::ExprKind::Literal(a::Literal::Int(raw)) => {
                        parse_int_lit(raw).and_then(|v| usize::try_from(v).ok())
                    }
                    a::ExprKind::Path { segments, .. } if segments.len() == 1 => self
                        .catalog
                        .int_consts
                        .get(&segments[0].name)
                        .copied()
                        .and_then(|v| usize::try_from(v).ok()),
                    _ => None,
                }
                .ok_or_else(|| LowerError {
                    message:
                        "array repeat count must be a non-negative compile-time integer constant"
                            .to_string(),
                })?;
                let (elem_hint, expected_len) = match hint {
                    Some(m::MirType::Array { elem, len }) => (Some(elem.as_ref()), Some(*len)),
                    Some(m::MirType::Slice(elem)) => (Some(elem.as_ref()), None),
                    _ => (None, None),
                };
                if let Some(exp) = expected_len
                    && n != exp
                {
                    return Err(LowerError {
                        message: format!(
                            "array repeat length mismatch: expected `{exp}` elements, found `{n}`"
                        ),
                    });
                }
                let (val_op, val_ty) = self.lower_expr(value, elem_hint)?;
                let elem_ty = elem_hint.cloned().unwrap_or(val_ty);
                let arr_ty = m::MirType::Array {
                    elem: Box::new(elem_ty),
                    len: n,
                };
                let dst = self.fresh_tmp(arr_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::ArrayRepeat {
                        value: val_op,
                        len: n,
                    },
                });
                Ok((m::Operand::Local(dst), arr_ty))
            }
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
                match name.name.as_str() {
                    "ptr_of" => {
                        let arg = args.first().ok_or_else(|| LowerError {
                            message: "`@ptr_of` requires 1 argument".to_string(),
                        })?;
                        let (addr_op, addr_ty) = match self.lower_addr_of_place(&arg.expr) {
                            Ok(res) => res,
                            Err(_) => {
                                let (val_op, val_ty) = self.lower_expr(&arg.expr, None)?;
                                let tmp = self.fresh_tmp(val_ty.clone());
                                self.cur_stmts.push(m::Statement::Assign {
                                    dst: tmp.clone(),
                                    rvalue: m::Rvalue::Use(val_op),
                                });
                                let ptr_ty = m::MirType::MutPtr(Box::new(val_ty));
                                let addr_dst = self.fresh_tmp(ptr_ty.clone());
                                self.cur_stmts.push(m::Statement::Assign {
                                    dst: addr_dst.clone(),
                                    rvalue: m::Rvalue::AddrOfPlace {
                                        root: tmp,
                                        fields: Vec::new(),
                                    },
                                });
                                (m::Operand::Local(addr_dst), ptr_ty)
                            }
                        };
                        let target_ty = match (&addr_ty, hint) {
                            (_, Some(m::MirType::Str)) => m::MirType::Str,
                            (_, Some(m::MirType::Ptr)) => m::MirType::Ptr,
                            (m::MirType::MutPtr(inner), _)
                                if matches!(inner.as_ref(), m::MirType::U8 | m::MirType::I8) =>
                            {
                                m::MirType::Str
                            }
                            _ => m::MirType::Ptr,
                        };
                        let dst = self.fresh_tmp(target_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: addr_op,
                                target_ty: target_ty.clone(),
                            },
                        });
                        Ok((m::Operand::Local(dst), target_ty))
                    }
                    "ptr_mut" => {
                        let arg = args.first().ok_or_else(|| LowerError {
                            message: "`@ptr_mut` requires 1 `inout` argument".to_string(),
                        })?;
                        let (addr_op, _) = self.lower_addr_of_place(&arg.expr)?;
                        let target_ty = m::MirType::Ptr;
                        let dst = self.fresh_tmp(target_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: addr_op,
                                target_ty: target_ty.clone(),
                            },
                        });
                        Ok((m::Operand::Local(dst), target_ty))
                    }
                    "int_to_ptr" => {
                        let arg = args.first().ok_or_else(|| LowerError {
                            message: "`@int_to_ptr` requires 1 address argument".to_string(),
                        })?;
                        let target_ty = match type_args.first() {
                            Some(a::TypeArg::Type(t)) => match &t.kind {
                                a::TypeKind::RawPtr { .. } => lower_mir_type(t, self.catalog)?,
                                _ => {
                                    let inner = lower_mir_type(t, self.catalog)?;
                                    if matches!(inner, m::MirType::U8 | m::MirType::I8) {
                                        m::MirType::Str
                                    } else {
                                        m::MirType::Ptr
                                    }
                                }
                            },
                            _ => m::MirType::Ptr,
                        };
                        let (addr_op, _) = self.lower_expr(&arg.expr, Some(&m::MirType::Usize))?;
                        let dst = self.fresh_tmp(target_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: addr_op,
                                target_ty: target_ty.clone(),
                            },
                        });
                        Ok((m::Operand::Local(dst), target_ty))
                    }
                    "ptr_to_int" => {
                        let arg = args.first().ok_or_else(|| LowerError {
                            message: "`@ptr_to_int` requires 1 pointer argument".to_string(),
                        })?;
                        let (ptr_op, _) = self.lower_expr(&arg.expr, None)?;
                        let dst = self.fresh_tmp(m::MirType::Usize);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: ptr_op,
                                target_ty: m::MirType::Usize,
                            },
                        });
                        Ok((m::Operand::Local(dst), m::MirType::Usize))
                    }
                    "volatile_read" => {
                        let val_ty = match type_args.first() {
                            Some(a::TypeArg::Type(t)) => lower_mir_type(t, self.catalog)?,
                            _ => {
                                return Err(LowerError {
                                    message: "`@volatile_read` requires a type argument `.[T]`"
                                        .to_string(),
                                });
                            }
                        };
                        let arg = args.first().ok_or_else(|| LowerError {
                            message: "`@volatile_read` requires 1 pointer argument".to_string(),
                        })?;
                        let (ptr_op, _) = self.lower_expr(&arg.expr, None)?;
                        let dst = self.fresh_tmp(val_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::VolatileRead {
                                ptr: ptr_op,
                                val_ty: val_ty.clone(),
                            },
                        });
                        Ok((m::Operand::Local(dst), val_ty))
                    }
                    "volatile_write" => {
                        let val_ty = match type_args.first() {
                            Some(a::TypeArg::Type(t)) => lower_mir_type(t, self.catalog)?,
                            _ => {
                                return Err(LowerError {
                                    message: "`@volatile_write` requires a type argument `.[T]`"
                                        .to_string(),
                                });
                            }
                        };
                        let ptr_arg = args.first().ok_or_else(|| LowerError {
                            message: "`@volatile_write` requires 2 arguments (ptr, val)"
                                .to_string(),
                        })?;
                        let val_arg = args.get(1).ok_or_else(|| LowerError {
                            message: "`@volatile_write` requires 2 arguments (ptr, val)"
                                .to_string(),
                        })?;
                        let (ptr_op, _) = self.lower_expr(&ptr_arg.expr, None)?;
                        let (val_op, _) = self.lower_expr(&val_arg.expr, Some(&val_ty))?;
                        self.cur_stmts.push(m::Statement::VolatileWrite {
                            ptr: ptr_op,
                            val_ty,
                            value: val_op,
                        });
                        Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
                    }
                    _ => unreachable!(),
                }
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if parse_mir_arith_intrinsic(&name.name).is_some() => {
                let op = parse_mir_arith_intrinsic(&name.name).unwrap();
                let int_ty = match type_args.first() {
                    Some(a::TypeArg::Type(t)) => lower_mir_type(t, self.catalog)?,
                    _ => {
                        return Err(LowerError {
                            message: format!(
                                "`@{}` requires a fixed-width integer type argument `.[T]`",
                                name.name
                            ),
                        });
                    }
                };
                match op {
                    m::ArithIntrinsicOp::CheckedAdd
                    | m::ArithIntrinsicOp::CheckedSub
                    | m::ArithIntrinsicOp::CheckedMul
                    | m::ArithIntrinsicOp::CheckedDiv => {
                        if args.len() != 3 {
                            return Err(LowerError {
                                message: format!(
                                    "`@{}` requires 3 arguments (a, b, inout out)",
                                    name.name
                                ),
                            });
                        }
                        let (a_op, _) = self.lower_expr(&args[0].expr, Some(&int_ty))?;
                        let (b_op, _) = self.lower_expr(&args[1].expr, Some(&int_ty))?;
                        let (out_ptr, _) = self.lower_addr_of_place(&args[2].expr)?;
                        let dst = self.fresh_tmp(m::MirType::Bool);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::ArithIntrinsic {
                                op,
                                int_ty,
                                args: vec![a_op, b_op, out_ptr],
                            },
                        });
                        Ok((m::Operand::Local(dst), m::MirType::Bool))
                    }
                    m::ArithIntrinsicOp::SatClamp => {
                        if args.len() != 3 {
                            return Err(LowerError {
                                message: "`@sat_clamp` requires 3 arguments (x, lo, hi)"
                                    .to_string(),
                            });
                        }
                        let (x_op, _) = self.lower_expr(&args[0].expr, Some(&int_ty))?;
                        let (lo_op, _) = self.lower_expr(&args[1].expr, Some(&int_ty))?;
                        let (hi_op, _) = self.lower_expr(&args[2].expr, Some(&int_ty))?;
                        let dst = self.fresh_tmp(int_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::ArithIntrinsic {
                                op,
                                int_ty: int_ty.clone(),
                                args: vec![x_op, lo_op, hi_op],
                            },
                        });
                        Ok((m::Operand::Local(dst), int_ty))
                    }
                    _ => {
                        if args.len() != 2 {
                            return Err(LowerError {
                                message: format!("`@{}` requires 2 arguments (a, b)", name.name),
                            });
                        }
                        let (a_op, _) = self.lower_expr(&args[0].expr, Some(&int_ty))?;
                        let (b_op, _) = self.lower_expr(&args[1].expr, Some(&int_ty))?;
                        let dst = self.fresh_tmp(int_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::ArithIntrinsic {
                                op,
                                int_ty: int_ty.clone(),
                                args: vec![a_op, b_op],
                            },
                        });
                        Ok((m::Operand::Local(dst), int_ty))
                    }
                }
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if matches!(name.name.as_str(), "bf_get" | "bf_set") => {
                let int_ty = match type_args.first() {
                    Some(a::TypeArg::Type(t)) => lower_mir_type(t, self.catalog)?,
                    _ => {
                        return Err(LowerError {
                            message: format!(
                                "`@{}` requires an unsigned integer type argument `.[T]`",
                                name.name
                            ),
                        });
                    }
                };
                if name.name == "bf_get" {
                    if args.len() != 3 {
                        return Err(LowerError {
                            message: "`@bf_get` requires 3 arguments (raw, offset, width)"
                                .to_string(),
                        });
                    }
                    let (raw, _) = self.lower_expr(&args[0].expr, Some(&int_ty))?;
                    let (offset, _) = self.lower_expr(&args[1].expr, Some(&m::MirType::U32))?;
                    let (width, _) = self.lower_expr(&args[2].expr, Some(&m::MirType::U32))?;
                    let dst = self.fresh_tmp(int_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::BitfieldGet {
                            raw,
                            offset,
                            width,
                            int_ty: int_ty.clone(),
                        },
                    });
                    Ok((m::Operand::Local(dst), int_ty))
                } else {
                    if args.len() != 4 {
                        return Err(LowerError {
                            message: "`@bf_set` requires 4 arguments (raw, offset, width, val)"
                                .to_string(),
                        });
                    }
                    let (raw, _) = self.lower_expr(&args[0].expr, Some(&int_ty))?;
                    let (offset, _) = self.lower_expr(&args[1].expr, Some(&m::MirType::U32))?;
                    let (width, _) = self.lower_expr(&args[2].expr, Some(&m::MirType::U32))?;
                    let (val, _) = self.lower_expr(&args[3].expr, Some(&int_ty))?;
                    let dst = self.fresh_tmp(int_ty.clone());
                    self.cur_stmts.push(m::Statement::Assign {
                        dst: dst.clone(),
                        rvalue: m::Rvalue::BitfieldSet {
                            raw,
                            offset,
                            width,
                            val,
                            int_ty: int_ty.clone(),
                        },
                    });
                    Ok((m::Operand::Local(dst), int_ty))
                }
            }
            a::ExprKind::BuiltinCall {
                name,
                type_args,
                args,
            } if matches!(name.name.as_str(), "mmio" | "mmio_read" | "mmio_write") => {
                match name.name.as_str() {
                    "mmio" => {
                        let arg = args.first().ok_or_else(|| LowerError {
                            message: "`@mmio` requires 2 arguments (addr, RO|WO|RW)".to_string(),
                        })?;
                        let (addr_op, _) = self.lower_expr(&arg.expr, Some(&m::MirType::Usize))?;
                        let dst = self.fresh_tmp(m::MirType::Usize);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: addr_op,
                                target_ty: m::MirType::Usize,
                            },
                        });
                        Ok((m::Operand::Local(dst), m::MirType::Usize))
                    }
                    "mmio_read" => {
                        let reg_arg = args.first().ok_or_else(|| LowerError {
                            message: "`@mmio_read` requires 1 register argument".to_string(),
                        })?;
                        let reg_name = match &reg_arg.expr.kind {
                            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                                Some(segments[0].name.as_str())
                            }
                            _ => None,
                        };
                        let (addr_op, val_ty) = if let Some(rname) = reg_name
                            && let Some((addr, mty)) = self.catalog.mmio_regs.get(rname)
                        {
                            (m::Operand::Const(m::ConstValue::U64(*addr)), mty.clone())
                        } else {
                            let vty = match type_args.first() {
                                Some(a::TypeArg::Type(t)) => lower_mir_type(t, self.catalog)?,
                                _ => reg_name
                                    .and_then(|n| self.mmio_local_tys.get(n).cloned())
                                    .unwrap_or(m::MirType::U32),
                            };
                            let (op, _) =
                                self.lower_expr(&reg_arg.expr, Some(&m::MirType::Usize))?;
                            (op, vty)
                        };
                        let ptr_tmp = self.fresh_tmp(m::MirType::Ptr);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: ptr_tmp.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: addr_op,
                                target_ty: m::MirType::Ptr,
                            },
                        });
                        let dst = self.fresh_tmp(val_ty.clone());
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: dst.clone(),
                            rvalue: m::Rvalue::VolatileRead {
                                ptr: m::Operand::Local(ptr_tmp),
                                val_ty: val_ty.clone(),
                            },
                        });
                        Ok((m::Operand::Local(dst), val_ty))
                    }
                    "mmio_write" => {
                        let reg_arg = args.first().ok_or_else(|| LowerError {
                            message: "`@mmio_write` requires 2 arguments (reg, val)".to_string(),
                        })?;
                        let val_arg = args.get(1).ok_or_else(|| LowerError {
                            message: "`@mmio_write` requires 2 arguments (reg, val)".to_string(),
                        })?;
                        let reg_name = match &reg_arg.expr.kind {
                            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                                Some(segments[0].name.as_str())
                            }
                            _ => None,
                        };
                        let (addr_op, val_ty) = if let Some(rname) = reg_name
                            && let Some((addr, mty)) = self.catalog.mmio_regs.get(rname)
                        {
                            (m::Operand::Const(m::ConstValue::U64(*addr)), mty.clone())
                        } else {
                            let vty = match type_args.first() {
                                Some(a::TypeArg::Type(t)) => lower_mir_type(t, self.catalog)?,
                                _ => reg_name
                                    .and_then(|n| self.mmio_local_tys.get(n).cloned())
                                    .unwrap_or(m::MirType::U32),
                            };
                            let (op, _) =
                                self.lower_expr(&reg_arg.expr, Some(&m::MirType::Usize))?;
                            (op, vty)
                        };
                        let ptr_tmp = self.fresh_tmp(m::MirType::Ptr);
                        self.cur_stmts.push(m::Statement::Assign {
                            dst: ptr_tmp.clone(),
                            rvalue: m::Rvalue::Cast {
                                val: addr_op,
                                target_ty: m::MirType::Ptr,
                            },
                        });
                        let (val_op, _) = self.lower_expr(&val_arg.expr, Some(&val_ty))?;
                        self.cur_stmts.push(m::Statement::VolatileWrite {
                            ptr: m::Operand::Local(ptr_tmp),
                            val_ty,
                            value: val_op,
                        });
                        Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
                    }
                    _ => unreachable!(),
                }
            }
            a::ExprKind::Cast { expr: inner, ty } => {
                let target_ty = lower_mir_type(ty, self.catalog)?;
                let (inner_op, inner_ty) = self.lower_expr(inner, Some(&target_ty))?;
                if inner_ty == target_ty {
                    return Ok((inner_op, target_ty));
                }
                let dst = self.fresh_tmp(target_ty.clone());
                self.cur_stmts.push(m::Statement::Assign {
                    dst: dst.clone(),
                    rvalue: m::Rvalue::Cast {
                        val: inner_op,
                        target_ty: target_ty.clone(),
                    },
                });
                Ok((m::Operand::Local(dst), target_ty))
            }
            a::ExprKind::Return { value } => {
                match value {
                    Some(v) => self.emit_return_expr(v)?,
                    None => {
                        self.emit_scheduled_drops(None);
                        let dead = self.fresh_bb("after_ret");
                        self.finish_block(m::Terminator::Return(None), dead);
                    }
                }
                Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
            }
            a::ExprKind::Fail { error } => {
                self.emit_fail(error)?;
                Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
            }
            a::ExprKind::Block(blk) | a::ExprKind::Raw { body: blk, .. } => {
                for s in &blk.stmts {
                    self.lower_stmt(s)?;
                }
                if let Some(tail) = &blk.tail {
                    self.lower_expr(tail, hint)
                } else {
                    Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
                }
            }
            other => Err(LowerError {
                message: format!("expression `{other:?}` not yet supported in M1 MIR lowering"),
            }),
        }
    }

    fn lower_if_expr(
        &mut self,
        cond: &a::Expr,
        then_branch: &a::Block,
        else_branch: Option<&a::Expr>,
        hint: Option<&m::MirType>,
    ) -> Result<(m::Operand, m::MirType), LowerError> {
        let (cond_op, _) = self.lower_expr(cond, Some(&m::MirType::Bool))?;
        let then_bb = self.fresh_bb("if_then");
        let else_bb = self.fresh_bb("if_else");
        let join_bb = self.fresh_bb("if_join");
        let res_dst = format!("_if{}", self.next_tmp);
        self.next_tmp += 1;

        self.finish_block(
            m::Terminator::Branch {
                cond: cond_op,
                then_bb: then_bb.clone(),
                else_bb: else_bb.clone(),
            },
            then_bb,
        );

        let mut inferred_res_ty: Option<m::MirType> = hint.cloned();

        // Then branch
        let saved_aliases = self.local_aliases.clone();
        for s in &then_branch.stmts {
            self.lower_stmt(s)?;
        }
        if let Some(tail) = &then_branch.tail {
            let (then_op, then_ty) = self.lower_expr(tail, inferred_res_ty.as_ref())?;
            if self.type_needs_drop(&then_ty) {
                self.mark_expr_moved(tail);
            }
            if !self.cur_label.starts_with("after_") && then_ty != m::MirType::Unit {
                if inferred_res_ty.is_none() {
                    inferred_res_ty = Some(then_ty);
                }
                self.cur_stmts.push(m::Statement::Assign {
                    dst: res_dst.clone(),
                    rvalue: m::Rvalue::Use(then_op),
                });
            }
        }
        self.local_aliases = saved_aliases.clone();
        self.finish_block(m::Terminator::Goto(join_bb.clone()), else_bb);

        // Else branch
        if let Some(eb) = else_branch {
            let (else_op, else_ty) = self.lower_expr(eb, inferred_res_ty.as_ref())?;
            if self.type_needs_drop(&else_ty) {
                match &eb.kind {
                    a::ExprKind::Block(b) | a::ExprKind::Raw { body: b, .. } => {
                        if let Some(tail) = &b.tail {
                            self.mark_expr_moved(tail);
                        }
                    }
                    _ => self.mark_expr_moved(eb),
                }
            }
            if !self.cur_label.starts_with("after_") && else_ty != m::MirType::Unit {
                if inferred_res_ty.is_none() {
                    inferred_res_ty = Some(else_ty);
                }
                self.cur_stmts.push(m::Statement::Assign {
                    dst: res_dst.clone(),
                    rvalue: m::Rvalue::Use(else_op),
                });
            }
        }
        self.local_aliases = saved_aliases;
        self.finish_block(m::Terminator::Goto(join_bb.clone()), join_bb);

        let final_ty = inferred_res_ty.unwrap_or(m::MirType::Unit);
        if final_ty != m::MirType::Unit {
            self.locals
                .push(m::MirLocal::new(res_dst.clone(), final_ty.clone()));
            self.var_types.insert(res_dst.clone(), final_ty.clone());
            Ok((m::Operand::Local(res_dst), final_ty))
        } else {
            Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
        }
    }

    fn lower_match_expr(
        &mut self,
        scrutinee: &a::Expr,
        arms: &[a::MatchArm],
        hint: Option<&m::MirType>,
    ) -> Result<(m::Operand, m::MirType), LowerError> {
        let (scrut_op, scrut_ty) = self.lower_expr(scrutinee, None)?;
        let is_scalar_switch = matches!(
            scrut_ty,
            m::MirType::Bool
                | m::MirType::I8
                | m::MirType::I16
                | m::MirType::I32
                | m::MirType::I64
                | m::MirType::U8
                | m::MirType::U16
                | m::MirType::U32
                | m::MirType::U64
                | m::MirType::Usize
        );

        let (enum_name_opt, edef_opt) = if is_scalar_switch {
            (None, None)
        } else {
            let enum_name = match scrut_ty {
                m::MirType::Enum(en) => en,
                other => {
                    return Err(LowerError {
                        message: format!(
                            "`match` scrutinee must be an enum, bool, or integer, found `{other:?}`"
                        ),
                    });
                }
            };
            let edef = self
                .enum_defs
                .get(&enum_name)
                .cloned()
                .ok_or_else(|| LowerError {
                    message: format!("unknown enum `{enum_name}` in `match`"),
                })?;
            (Some(enum_name), Some(edef))
        };

        let join_bb = self.fresh_bb("match_join");
        let res_dst = format!("_m{}", self.next_tmp);
        self.next_tmp += 1;

        let mut arm_bbs = Vec::with_capacity(arms.len());
        let mut tag_cases: Vec<(u32, String)> = Vec::new();
        let mut int_cases: Vec<(i64, String)> = Vec::new();
        let mut default_bb: Option<String> = None;

        if let Some(edef) = edef_opt.as_ref() {
            let enum_name = enum_name_opt.as_deref().unwrap_or("");
            for arm in arms {
                let bb = self.fresh_bb("match_arm");
                match &arm.pattern.kind {
                    a::PatternKind::Wildcard => {
                        default_bb = Some(bb.clone());
                    }
                    a::PatternKind::Variant { path, .. } => {
                        let vname = path.last().map(|s| s.name.as_str()).unwrap_or("");
                        let vdef =
                            edef.variants
                                .iter()
                                .find(|v| v.name == vname)
                                .ok_or_else(|| LowerError {
                                    message: format!("enum `{enum_name}` has no variant `{vname}`"),
                                })?;
                        tag_cases.push((vdef.tag, bb.clone()));
                    }
                    a::PatternKind::Ident(id) => {
                        if let Some(vdef) = edef.variants.iter().find(|v| v.name == id.name) {
                            tag_cases.push((vdef.tag, bb.clone()));
                        } else {
                            default_bb = Some(bb.clone());
                        }
                    }
                    _ => {
                        default_bb = Some(bb.clone());
                    }
                }
                arm_bbs.push(bb);
            }
        } else {
            fn collect_scalar_pat(
                pat: &a::Pattern,
                bb: &str,
                int_cases: &mut Vec<(i64, String)>,
                default_bb: &mut Option<String>,
            ) {
                match &pat.kind {
                    a::PatternKind::Wildcard => {
                        *default_bb = Some(bb.to_string());
                    }
                    a::PatternKind::Ident(id) if id.name == "_" => {
                        *default_bb = Some(bb.to_string());
                    }
                    a::PatternKind::Literal(a::Literal::Bool(b)) => {
                        int_cases.push((if *b { 1 } else { 0 }, bb.to_string()));
                    }
                    a::PatternKind::Literal(a::Literal::Int(raw)) => {
                        let cleaned: String = raw.chars().filter(|c| *c != '_').collect();
                        let val = if let Some(hex) = cleaned
                            .strip_prefix("0x")
                            .or_else(|| cleaned.strip_prefix("0X"))
                        {
                            i64::from_str_radix(hex, 16).unwrap_or(0)
                        } else if let Some(bin) = cleaned
                            .strip_prefix("0b")
                            .or_else(|| cleaned.strip_prefix("0B"))
                        {
                            i64::from_str_radix(bin, 2).unwrap_or(0)
                        } else {
                            cleaned.parse::<i64>().unwrap_or(0)
                        };
                        int_cases.push((val, bb.to_string()));
                    }
                    a::PatternKind::Or(alts) => {
                        for alt in alts {
                            collect_scalar_pat(alt, bb, int_cases, default_bb);
                        }
                    }
                    _ => {
                        *default_bb = Some(bb.to_string());
                    }
                }
            }
            for arm in arms {
                let bb = self.fresh_bb("match_arm");
                collect_scalar_pat(&arm.pattern, &bb, &mut int_cases, &mut default_bb);
                arm_bbs.push(bb);
            }
        }

        let need_trap = default_bb.is_none();
        let switch_default = default_bb.unwrap_or_else(|| self.fresh_bb("match_unreachable"));
        let first_next = arm_bbs.first().cloned().unwrap_or_else(|| join_bb.clone());
        let term = if edef_opt.is_some() {
            m::Terminator::SwitchTag {
                scrutinee: scrut_op.clone(),
                cases: tag_cases,
                default_bb: switch_default.clone(),
            }
        } else {
            m::Terminator::SwitchInt {
                scrutinee: scrut_op.clone(),
                cases: int_cases,
                default_bb: switch_default.clone(),
            }
        };
        self.finish_block(term, first_next);

        let mut inferred_res_ty: Option<m::MirType> = hint.cloned();

        for (idx, arm) in arms.iter().enumerate() {
            self.cur_label = arm_bbs[idx].clone();
            self.cur_stmts.clear();
            let saved_aliases = self.local_aliases.clone();

            // Extract payload bindings for variant patterns.
            if let (Some(edef), a::PatternKind::Variant { path, args }) =
                (edef_opt.as_ref(), &arm.pattern.kind)
            {
                let vname = path.last().map(|s| s.name.as_str()).unwrap_or("");
                if let Some(vdef) = edef.variants.iter().find(|v| v.name == vname) {
                    for (pidx, pat) in args.iter().enumerate() {
                        if let a::PatternKind::Ident(id) = &pat.kind
                            && id.name != "_"
                            && expr_references_var(&arm.body, &id.name)
                            && let Some((fname, fty)) = vdef.payload.get(pidx)
                        {
                            let dst = self.declare_local(&id.name, fty.clone());
                            self.cur_stmts.push(m::Statement::Assign {
                                dst,
                                rvalue: m::Rvalue::EnumPayload {
                                    scrutinee: scrut_op.clone(),
                                    variant: vdef.name.clone(),
                                    field: fname.clone(),
                                },
                            });
                        }
                    }
                }
            }

            let (arm_op, arm_ty) = self.lower_expr(&arm.body, inferred_res_ty.as_ref())?;
            self.local_aliases = saved_aliases;

            if arm_ty != m::MirType::Unit {
                if inferred_res_ty.is_none() {
                    inferred_res_ty = Some(arm_ty);
                }
                self.cur_stmts.push(m::Statement::Assign {
                    dst: res_dst.clone(),
                    rvalue: m::Rvalue::Use(arm_op),
                });
            }

            let next_lbl = arm_bbs
                .get(idx + 1)
                .cloned()
                .unwrap_or_else(|| join_bb.clone());
            self.finish_block(m::Terminator::Goto(join_bb.clone()), next_lbl);
        }

        if need_trap {
            self.blocks.push(m::BasicBlock {
                label: switch_default,
                statements: Vec::new(),
                terminator: m::Terminator::Trap(format!(
                    "non-exhaustive match on `{}`",
                    enum_name_opt.as_deref().unwrap_or("scalar")
                )),
            });
        }

        self.cur_label = join_bb;
        self.cur_stmts.clear();

        let final_ty = inferred_res_ty.unwrap_or(m::MirType::Unit);
        if final_ty != m::MirType::Unit {
            self.locals
                .push(m::MirLocal::new(res_dst.clone(), final_ty.clone()));
            self.var_types.insert(res_dst.clone(), final_ty.clone());
            Ok((m::Operand::Local(res_dst), final_ty))
        } else {
            Ok((m::Operand::Const(m::ConstValue::U8(0)), m::MirType::Unit))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_fn(
    source: &SourceFile,
    f: &a::FnDecl,
    body: &a::Block,
    mir_name: String,
    linkage: m::Linkage,
    export_c: bool,
    witness_self_struct: Option<&str>,
    is_drop_impl: bool,
    ret_ty_override: Option<m::MirType>,
    catalog: &TypeCatalog,
    struct_fields: &HashMap<String, Vec<(String, m::MirType)>>,
    enum_defs: &HashMap<String, m::MirEnumDef>,
    interface_defs: &HashMap<String, m::MirInterfaceDef>,
    impl_pairs: &HashSet<(String, String)>,
    fn_sigs: &HashMap<String, m::MirType>,
    fn_param_types: &HashMap<String, Vec<m::MirType>>,
    extern_c_fns: &HashSet<String>,
    report: &CheckReport,
    audit_contracts: bool,
) -> Result<m::MirFunction, LowerError> {
    let mut params = Vec::new();
    let mut sink_drop_params: Vec<(String, m::MirType)> = Vec::new();
    let mut drop_self_struct: Option<String> = None;
    for (idx, p) in f.params.iter().enumerate() {
        if witness_self_struct.is_some() && idx == 0 && p.name.name == "self" {
            // Witness vtable methods always receive erased `void *self`.
            params.push(m::MirParam::new("self", m::MirType::Ptr));
            continue;
        }
        let mty = lower_mir_type(&p.ty, catalog)?;
        let is_resilient = matches!(mty, m::MirType::ResilientHandle(_));
        if p.mode == a::ParamMode::Sink {
            if is_drop_impl && p.name.name == "self" {
                if let m::MirType::FrozenStruct(sname) = &mty {
                    drop_self_struct = Some(sname.clone());
                }
            } else {
                sink_drop_params.push((p.name.name.clone(), mty.clone()));
            }
        }
        params.push(if p.mode == a::ParamMode::Inout && !is_resilient {
            m::MirParam::inout(p.name.name.clone(), mty)
        } else {
            m::MirParam::new(p.name.name.clone(), mty)
        });
    }
    let ret_ty = match ret_ty_override {
        Some(ty) => ty,
        None => lower_fn_ret_mir_type(f, catalog, linkage == m::Linkage::EntryMain)?,
    };

    let mut lowerer = FnLowerer::new(
        &params,
        ret_ty.clone(),
        witness_self_struct,
        catalog,
        struct_fields,
        enum_defs,
        interface_defs,
        impl_pairs,
        fn_sigs,
        fn_param_types,
        extern_c_fns,
    );
    lowerer.drop_self_struct = drop_self_struct;
    for (pname, pty) in &sink_drop_params {
        lowerer.register_drop_local(pname, pty);
    }

    // Lower `where` clauses: omit runtime trap when `fermix-check` statically proved the contract!
    // In `--profile=audit` mode, enforce BOTH `requires` and `static requires` unconditionally.
    let mut requires_exprs: Vec<&a::Expr> = Vec::new();
    for wp in &f.where_clause {
        let cond_and_span = match wp {
            a::WherePredicate::Requires { expr, span } => {
                requires_exprs.push(expr);
                Some((expr, *span))
            }
            a::WherePredicate::StaticRequires { expr, span } => {
                requires_exprs.push(expr);
                if audit_contracts {
                    Some((expr, *span))
                } else {
                    None
                }
            }
            a::WherePredicate::StaticEnsures { .. }
            | a::WherePredicate::Ensures { .. }
            | a::WherePredicate::Invariant { .. }
            | a::WherePredicate::TypeBound { .. } => None,
        };
        if let Some((expr, span)) = cond_and_span {
            let lc = source.line_col(span.start);
            let hspan = HSpan::new(source.name(), span.start, span.end, lc.line, lc.column);
            if audit_contracts || !report.is_contract_statically_proven(&hspan) {
                let (cond_op, _) = lowerer.lower_expr(expr, Some(&m::MirType::Bool))?;
                lowerer.cur_stmts.push(m::Statement::WhereTrap {
                    condition: cond_op,
                    message: format!("where clause violated in `{}`", f.name.name),
                });
            }
        }
    }
    emit_proven_slice_bounds_from_requires(&requires_exprs, &params, &mut lowerer.cur_stmts);

    lowerer.lower_block(body)?;

    // Ensure the trailing block emits deterministic LIFO drops and terminates cleanly.
    let trailing_dead = lowerer.cur_label.starts_with("after_ret")
        || lowerer.cur_label.starts_with("after_fail")
        || lowerer.cur_label.starts_with("after_yield");
    if !trailing_dead
        && (ret_ty == m::MirType::Unit
            || (linkage == m::Linkage::EntryMain && ret_ty == m::MirType::I32))
    {
        lowerer.emit_scheduled_drops(None);
    }

    // Ensure the trailing block terminates cleanly.
    let default_ret = if linkage == m::Linkage::EntryMain && ret_ty == m::MirType::I32 {
        m::Terminator::Return(Some(m::Operand::Const(m::ConstValue::I32(0))))
    } else if ret_ty == m::MirType::Unit {
        m::Terminator::Return(None)
    } else {
        m::Terminator::Trap(format!("missing return in `{}`", f.name.name))
    };
    lowerer.blocks.push(m::BasicBlock {
        label: lowerer.cur_label,
        statements: lowerer.cur_stmts,
        terminator: default_ret,
    });

    Ok(m::MirFunction {
        name: mir_name,
        linkage,
        export_c,
        params,
        ret_ty,
        locals: lowerer.locals,
        blocks: lowerer.blocks,
    })
}

fn block_references_var(block: &a::Block, name: &str) -> bool {
    for stmt in &block.stmts {
        let hit = match &stmt.kind {
            a::StmtKind::Let { value, .. } | a::StmtKind::Var { value, .. } => {
                expr_references_var(value, name)
            }
            a::StmtKind::Defer { body } => expr_references_var(body, name),
            a::StmtKind::Expr { expr, .. } => expr_references_var(expr, name),
            a::StmtKind::Item(_) | a::StmtKind::Empty => false,
        };
        if hit {
            return true;
        }
    }
    block
        .tail
        .as_ref()
        .is_some_and(|t| expr_references_var(t, name))
}

fn expr_references_var(expr: &a::Expr, name: &str) -> bool {
    match &expr.kind {
        a::ExprKind::Literal(_) | a::ExprKind::Continue | a::ExprKind::Error => false,
        a::ExprKind::Path { segments, .. } => segments.len() == 1 && segments[0].name == name,
        a::ExprKind::Unary { expr, .. }
        | a::ExprKind::Cast { expr, .. }
        | a::ExprKind::Try { expr } => expr_references_var(expr, name),
        a::ExprKind::Binary { lhs, rhs, .. } => {
            expr_references_var(lhs, name) || expr_references_var(rhs, name)
        }
        a::ExprKind::Assign { target, value, .. } => {
            expr_references_var(target, name) || expr_references_var(value, name)
        }
        a::ExprKind::Range { start, end, .. } => {
            start
                .as_deref()
                .is_some_and(|e| expr_references_var(e, name))
                || end.as_deref().is_some_and(|e| expr_references_var(e, name))
        }
        a::ExprKind::Field { receiver, .. } => expr_references_var(receiver, name),
        a::ExprKind::Index { receiver, index } => {
            expr_references_var(receiver, name) || expr_references_var(index, name)
        }
        a::ExprKind::Call { callee, args } => {
            expr_references_var(callee, name)
                || args.iter().any(|arg| expr_references_var(&arg.expr, name))
        }
        a::ExprKind::MethodCall { receiver, args, .. } => {
            expr_references_var(receiver, name)
                || args.iter().any(|arg| expr_references_var(&arg.expr, name))
        }
        a::ExprKind::BuiltinCall { args, .. } => {
            args.iter().any(|arg| expr_references_var(&arg.expr, name))
        }
        a::ExprKind::StructLit { fields, .. } => fields.iter().any(|f| {
            f.value
                .as_ref()
                .map_or(f.name.name == name, |v| expr_references_var(v, name))
        }),
        a::ExprKind::ArrayLit(elems) | a::ExprKind::TupleLit(elems) => {
            elems.iter().any(|e| expr_references_var(e, name))
        }
        a::ExprKind::ArrayRepeat { value, count } => {
            expr_references_var(value, name) || expr_references_var(count, name)
        }
        a::ExprKind::Block(blk)
        | a::ExprKind::Loop { body: blk, .. }
        | a::ExprKind::Comptime { body: blk }
        | a::ExprKind::Raw { body: blk, .. } => block_references_var(blk, name),
        a::ExprKind::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            expr_references_var(cond, name)
                || block_references_var(then_branch, name)
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_references_var(e, name))
        }
        a::ExprKind::While { cond, body } => {
            expr_references_var(cond, name) || block_references_var(body, name)
        }
        a::ExprKind::For { iter, body, .. } => {
            expr_references_var(iter, name) || block_references_var(body, name)
        }
        a::ExprKind::Match { scrutinee, arms } => {
            expr_references_var(scrutinee, name)
                || arms.iter().any(|arm| {
                    arm.guard
                        .as_ref()
                        .is_some_and(|g| expr_references_var(g, name))
                        || expr_references_var(&arm.body, name)
                })
        }
        a::ExprKind::With { bindings, body } => {
            bindings.iter().any(|b| expr_references_var(&b.value, name))
                || block_references_var(body, name)
        }
        a::ExprKind::Catch { expr, handler, .. } => {
            expr_references_var(expr, name) || expr_references_var(handler, name)
        }
        a::ExprKind::Return { value } | a::ExprKind::Break { value } => value
            .as_deref()
            .is_some_and(|e| expr_references_var(e, name)),
        a::ExprKind::Yield { value, .. } => expr_references_var(value, name),
        a::ExprKind::Fail { error } => expr_references_var(error, name),
    }
}

fn int_to_mir_const(v: i128, ty: &m::MirType) -> m::ConstValue {
    match ty {
        m::MirType::I8 => m::ConstValue::I8(v as i8),
        m::MirType::U8 => m::ConstValue::U8(v as u8),
        m::MirType::I16 => m::ConstValue::I16(v as i16),
        m::MirType::U16 => m::ConstValue::U16(v as u16),
        m::MirType::I32 => m::ConstValue::I32(v as i32),
        m::MirType::U32 => m::ConstValue::U32(v as u32),
        m::MirType::U64 => m::ConstValue::U64(v as u64),
        m::MirType::Usize => m::ConstValue::Usize(v as usize),
        _ => m::ConstValue::I64(v as i64),
    }
}

fn eval_mir_const(
    expr: &a::Expr,
    ty: &m::MirType,
    catalog: &TypeCatalog,
) -> Option<(m::ConstValue, Option<i128>)> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Bool(b)) => Some((m::ConstValue::Bool(*b), None)),
        a::ExprKind::Literal(a::Literal::String(s)) => Some((m::ConstValue::Str(s.clone()), None)),
        a::ExprKind::Literal(a::Literal::Char(c)) => {
            let v = *c as i128;
            Some((int_to_mir_const(v, ty), Some(v)))
        }
        a::ExprKind::Literal(a::Literal::Int(raw)) => {
            let v = parse_int_lit(raw)?;
            Some((int_to_mir_const(v, ty), Some(v)))
        }
        a::ExprKind::Literal(a::Literal::Float(raw)) => {
            let f: f64 = raw.replace('_', "").parse().ok()?;
            if matches!(ty, m::MirType::F32) {
                Some((m::ConstValue::F32(f as f32), None))
            } else {
                Some((m::ConstValue::F64(f), None))
            }
        }
        a::ExprKind::Unary {
            op: a::UnaryOp::Neg,
            expr: inner,
        } => match &inner.kind {
            a::ExprKind::Literal(a::Literal::Int(raw)) => {
                let v = -parse_int_lit(raw)?;
                Some((int_to_mir_const(v, ty), Some(v)))
            }
            a::ExprKind::Literal(a::Literal::Float(raw)) => {
                let f: f64 = -raw.replace('_', "").parse::<f64>().ok()?;
                if matches!(ty, m::MirType::F32) {
                    Some((m::ConstValue::F32(f as f32), None))
                } else {
                    Some((m::ConstValue::F64(f), None))
                }
            }
            a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
                let v = -(*catalog.int_consts.get(&segments[0].name)?);
                Some((int_to_mir_const(v, ty), Some(v)))
            }
            _ => None,
        },
        a::ExprKind::Path { segments, .. } if segments.len() == 1 => {
            let (_, cval) = catalog.consts.get(&segments[0].name)?;
            let iv = catalog.int_consts.get(&segments[0].name).copied();
            Some((cval.clone(), iv))
        }
        _ => None,
    }
}

fn block_has_control_flow(blk: &a::Block) -> bool {
    for stmt in &blk.stmts {
        if stmt_has_control_flow(stmt) {
            return true;
        }
    }
    blk.tail.as_deref().is_some_and(expr_has_control_flow)
}

fn stmt_has_control_flow(stmt: &a::Stmt) -> bool {
    match &stmt.kind {
        a::StmtKind::Let { value, .. } | a::StmtKind::Var { value, .. } => {
            expr_has_control_flow(value)
        }
        a::StmtKind::Expr { expr, .. } => expr_has_control_flow(expr),
        _ => false,
    }
}

fn expr_has_control_flow(expr: &a::Expr) -> bool {
    match &expr.kind {
        a::ExprKind::If { .. }
        | a::ExprKind::While { .. }
        | a::ExprKind::Loop { .. }
        | a::ExprKind::For { .. }
        | a::ExprKind::Match { .. }
        | a::ExprKind::Break { .. }
        | a::ExprKind::Continue
        | a::ExprKind::Return { .. }
        | a::ExprKind::Fail { .. }
        | a::ExprKind::Try { .. }
        | a::ExprKind::Catch { .. } => true,
        a::ExprKind::Block(b) | a::ExprKind::Raw { body: b, .. } => block_has_control_flow(b),
        a::ExprKind::Assign { target, value, .. } => {
            expr_has_control_flow(target) || expr_has_control_flow(value)
        }
        a::ExprKind::Binary { op, lhs, rhs } => {
            matches!(op, a::BinaryOp::And | a::BinaryOp::Or)
                || expr_has_control_flow(lhs)
                || expr_has_control_flow(rhs)
        }
        a::ExprKind::Unary { expr: inner, .. } | a::ExprKind::Cast { expr: inner, .. } => {
            expr_has_control_flow(inner)
        }
        a::ExprKind::BuiltinCall { name, .. } if name.name == "parallel" => true,
        _ => false,
    }
}

fn extract_slice_len_var(expr: &a::Expr) -> Option<String> {
    if let a::ExprKind::Field { receiver, field } = &expr.kind
        && field.name == "len"
        && let a::ExprKind::Path { segments, .. } = &receiver.kind
        && segments.len() == 1
    {
        return Some(segments[0].name.clone());
    }
    None
}

fn extract_ident_var(expr: &a::Expr) -> Option<String> {
    if let a::ExprKind::Path { segments, .. } = &expr.kind
        && segments.len() == 1
    {
        return Some(segments[0].name.clone());
    }
    None
}

fn extract_const_int(expr: &a::Expr) -> Option<i128> {
    match &expr.kind {
        a::ExprKind::Literal(a::Literal::Int(raw)) => parse_int_lit(raw),
        a::ExprKind::Unary {
            op: a::UnaryOp::Neg,
            expr: inner,
        } => extract_const_int(inner).map(|v| -v),
        _ => None,
    }
}

fn collect_conjuncts<'a>(expr: &'a a::Expr, out: &mut Vec<&'a a::Expr>) {
    if let a::ExprKind::Binary {
        op: a::BinaryOp::And,
        lhs,
        rhs,
    } = &expr.kind
    {
        collect_conjuncts(lhs, out);
        collect_conjuncts(rhs, out);
    } else {
        out.push(expr);
    }
}

fn emit_proven_slice_bounds_from_requires(
    requires_exprs: &[&a::Expr],
    params: &[m::MirParam],
    out: &mut Vec<m::Statement>,
) {
    if requires_exprs.is_empty() {
        return;
    }
    let mut conjuncts: Vec<&a::Expr> = Vec::new();
    for expr in requires_exprs {
        collect_conjuncts(expr, &mut conjuncts);
    }
    let mut non_neg_vars: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in params {
        if matches!(
            p.ty,
            m::MirType::U8
                | m::MirType::U16
                | m::MirType::U32
                | m::MirType::U64
                | m::MirType::Usize
        ) {
            non_neg_vars.insert(p.name.clone());
        }
    }
    for c in &conjuncts {
        if let a::ExprKind::Binary { op, lhs, rhs } = &c.kind {
            match op {
                a::BinaryOp::Ge => {
                    if let (Some(v), Some(n)) = (extract_ident_var(lhs), extract_const_int(rhs))
                        && n >= 0
                    {
                        non_neg_vars.insert(v);
                    }
                }
                a::BinaryOp::Gt => {
                    if let (Some(v), Some(n)) = (extract_ident_var(lhs), extract_const_int(rhs))
                        && n >= -1
                    {
                        non_neg_vars.insert(v);
                    }
                }
                a::BinaryOp::Le => {
                    if let (Some(n), Some(v)) = (extract_const_int(lhs), extract_ident_var(rhs))
                        && n >= 0
                    {
                        non_neg_vars.insert(v);
                    }
                }
                a::BinaryOp::Lt => {
                    if let (Some(n), Some(v)) = (extract_const_int(lhs), extract_ident_var(rhs))
                        && n >= -1
                    {
                        non_neg_vars.insert(v);
                    }
                }
                _ => {}
            }
        }
    }
    for c in &conjuncts {
        if let a::ExprKind::Binary { op, lhs, rhs } = &c.kind {
            match op {
                a::BinaryOp::Ge => {
                    if let (Some(slice), Some(n)) =
                        (extract_slice_len_var(lhs), extract_const_int(rhs))
                        && n > 0
                    {
                        out.push(m::Statement::AssumeSliceMinLen {
                            slice,
                            min_len: n as usize,
                        });
                    }
                }
                a::BinaryOp::Gt => {
                    if let (Some(slice), Some(n)) =
                        (extract_slice_len_var(lhs), extract_const_int(rhs))
                        && n >= 0
                    {
                        out.push(m::Statement::AssumeSliceMinLen {
                            slice,
                            min_len: (n + 1) as usize,
                        });
                    } else if let (Some(slice), Some(idx)) =
                        (extract_slice_len_var(lhs), extract_ident_var(rhs))
                        && non_neg_vars.contains(&idx)
                    {
                        out.push(m::Statement::AssumeSliceIdxLt { idx, slice });
                    }
                }
                a::BinaryOp::Le => {
                    if let (Some(n), Some(slice)) =
                        (extract_const_int(lhs), extract_slice_len_var(rhs))
                        && n > 0
                    {
                        out.push(m::Statement::AssumeSliceMinLen {
                            slice,
                            min_len: n as usize,
                        });
                    }
                }
                a::BinaryOp::Lt => {
                    if let (Some(n), Some(slice)) =
                        (extract_const_int(lhs), extract_slice_len_var(rhs))
                        && n >= 0
                    {
                        out.push(m::Statement::AssumeSliceMinLen {
                            slice,
                            min_len: (n + 1) as usize,
                        });
                    } else if let (Some(idx), Some(slice)) =
                        (extract_ident_var(lhs), extract_slice_len_var(rhs))
                        && non_neg_vars.contains(&idx)
                    {
                        out.push(m::Statement::AssumeSliceIdxLt { idx, slice });
                    }
                }
                a::BinaryOp::Eq => {
                    if let (Some(slice), Some(n)) =
                        (extract_slice_len_var(lhs), extract_const_int(rhs))
                        && n > 0
                    {
                        out.push(m::Statement::AssumeSliceMinLen {
                            slice,
                            min_len: n as usize,
                        });
                    } else if let (Some(n), Some(slice)) =
                        (extract_const_int(lhs), extract_slice_len_var(rhs))
                        && n > 0
                    {
                        out.push(m::Statement::AssumeSliceMinLen {
                            slice,
                            min_len: n as usize,
                        });
                    }
                }
                _ => {}
            }
        }
    }
}

fn parse_mir_arith_intrinsic(name: &str) -> Option<m::ArithIntrinsicOp> {
    match name {
        "sat_add" => Some(m::ArithIntrinsicOp::SatAdd),
        "sat_sub" => Some(m::ArithIntrinsicOp::SatSub),
        "sat_mul" => Some(m::ArithIntrinsicOp::SatMul),
        "sat_clamp" => Some(m::ArithIntrinsicOp::SatClamp),
        "wrap_add" => Some(m::ArithIntrinsicOp::WrapAdd),
        "wrap_sub" => Some(m::ArithIntrinsicOp::WrapSub),
        "wrap_mul" => Some(m::ArithIntrinsicOp::WrapMul),
        "checked_add" => Some(m::ArithIntrinsicOp::CheckedAdd),
        "checked_sub" => Some(m::ArithIntrinsicOp::CheckedSub),
        "checked_mul" => Some(m::ArithIntrinsicOp::CheckedMul),
        "checked_div" => Some(m::ArithIntrinsicOp::CheckedDiv),
        _ => None,
    }
}
