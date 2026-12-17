//! Core static checker for Fermix: types, mutable value semantics, local borrows,
//! explicit capabilities (`using`), fallible errors (`!`), `UninitBuf` state
//! transitions, and `where` contract static verification.

use crate::diag::{CheckReport, ContractRecord, ContractVerdict, Diagnostic, DiagnosticCode};
use crate::hir::{
    ArgMode, ArithIntrinsicKind, BinOp, BitfieldIntrinsicKind, BitfieldStructSpec, Capability,
    CmpOp, ContractTerm, EnumDef, Expr, ExtendedModule, FnAbi, FnDef, ImplDef, InterfaceDef,
    Literal, MatchPattern, MemIntrinsicKind, MmioAccess, MmioIntrinsicKind, MmioRegSpec, Module,
    ParamMode, Place, Predicate, Stmt, StructDef, SubscriptDef, Type, UnOp, V02ModuleMeta,
};
use crate::interval::{AbstractEnv, Interval, substitute_predicate};
use crate::span::Span;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone)]
enum OwnershipState {
    Initialized,
    Moved { moved_at: Span },
}

#[derive(Debug, Clone)]
enum BufState {
    Uninitialized {
        len: Option<usize>,
    },
    PartiallyInitialized {
        written_indices: BTreeSet<usize>,
        len: Option<usize>,
    },
    Initialized {
        len: Option<usize>,
    },
}

impl BufState {
    fn new_uninit(len: Option<usize>) -> Self {
        Self::Uninitialized { len }
    }

    fn mark_filled(&mut self) {
        let len = self.len();
        *self = Self::Initialized { len };
    }

    fn mark_index_written(&mut self, index: usize) {
        match self {
            Self::Initialized { .. } => {}
            Self::Uninitialized { len } => {
                let len = *len;
                let mut set = BTreeSet::new();
                set.insert(index);
                if let Some(n) = len
                    && n > 0
                    && set.len() == n
                    && (0..n).all(|i| set.contains(&i))
                {
                    *self = Self::Initialized { len: Some(n) };
                } else {
                    *self = Self::PartiallyInitialized {
                        written_indices: set,
                        len,
                    };
                }
            }
            Self::PartiallyInitialized {
                written_indices,
                len,
            } => {
                written_indices.insert(index);
                if let Some(n) = *len
                    && n > 0
                    && written_indices.len() == n
                    && (0..n).all(|i| written_indices.contains(&i))
                {
                    *self = Self::Initialized { len: Some(n) };
                }
            }
        }
    }

    fn len(&self) -> Option<usize> {
        match self {
            Self::Uninitialized { len }
            | Self::PartiallyInitialized { len, .. }
            | Self::Initialized { len } => *len,
        }
    }

    fn is_fully_initialized(&self) -> bool {
        matches!(self, Self::Initialized { .. })
    }

    fn is_index_readable(&self, const_index: Option<usize>) -> bool {
        match self {
            Self::Initialized { .. } => true,
            Self::PartiallyInitialized {
                written_indices, ..
            } => const_index.is_some_and(|i| written_indices.contains(&i)),
            Self::Uninitialized { .. } => false,
        }
    }

    fn join(&self, other: &Self) -> Self {
        let len = self.len().or_else(|| other.len());
        match (self, other) {
            (Self::Initialized { .. }, Self::Initialized { .. }) => Self::Initialized { len },
            (Self::Uninitialized { .. }, Self::Uninitialized { .. }) => Self::Uninitialized { len },
            (
                Self::PartiallyInitialized {
                    written_indices: a, ..
                },
                Self::PartiallyInitialized {
                    written_indices: b, ..
                },
            ) => {
                let inter: BTreeSet<usize> = a.intersection(b).copied().collect();
                if inter.is_empty() {
                    Self::Uninitialized { len }
                } else {
                    Self::PartiallyInitialized {
                        written_indices: inter,
                        len,
                    }
                }
            }
            (
                Self::Initialized { .. },
                Self::PartiallyInitialized {
                    written_indices, ..
                },
            )
            | (
                Self::PartiallyInitialized {
                    written_indices, ..
                },
                Self::Initialized { .. },
            ) => Self::PartiallyInitialized {
                written_indices: written_indices.clone(),
                len,
            },
            _ => Self::Uninitialized { len },
        }
    }
}

#[derive(Debug, Clone)]
struct VarInfo {
    ty: Type,
    mutable: bool,
    is_inout_param: bool,
    ownership: OwnershipState,
    buf_state: Option<BufState>,
    /// If this binding holds an unhandled fallible (`T ! E`) value, tracks where it was bound.
    unhandled_err: Option<Span>,
}

/// Evaluates an expression and returns its resolved type plus optional interval.
#[derive(Debug, Clone)]
struct ExprResult {
    ty: Type,
    interval: Interval,
    /// True if this expression represents a newly allocated `UninitBuf`.
    fresh_uninit_buf: Option<Option<usize>>,
    /// Statically known length when this expression produces a fresh slice/array literal.
    fresh_slice_len: Option<usize>,
}

impl ExprResult {
    fn new(ty: Type) -> Self {
        let interval = default_interval_for_type(&ty);
        Self {
            ty,
            interval,
            fresh_uninit_buf: None,
            fresh_slice_len: None,
        }
    }

    fn with_interval(ty: Type, interval: Interval) -> Self {
        Self {
            ty,
            interval,
            fresh_uninit_buf: None,
            fresh_slice_len: None,
        }
    }
}

fn default_interval_for_type(ty: &Type) -> Interval {
    match ty {
        Type::I8 => Interval::range(i8::MIN as i128, i8::MAX as i128),
        Type::I16 => Interval::range(i16::MIN as i128, i16::MAX as i128),
        Type::I32 => Interval::range(i32::MIN as i128, i32::MAX as i128),
        Type::I64 | Type::Isize => Interval::range(i64::MIN as i128, i64::MAX as i128),
        Type::U8 => Interval::range(0, u8::MAX as i128),
        Type::U16 => Interval::range(0, u16::MAX as i128),
        Type::U32 => Interval::range(0, u32::MAX as i128),
        Type::U64 => Interval::range(0, u64::MAX as i128),
        Type::Usize => Interval::non_negative(),
        _ => Interval::top(),
    }
}

fn interval_contained_in(src: Interval, target: Interval) -> bool {
    let min_ok = match (src.min, target.min) {
        (_, None) => true,
        (Some(s), Some(t)) => s >= t,
        (None, Some(_)) => false,
    };
    let max_ok = match (src.max, target.max) {
        (_, None) => true,
        (Some(s), Some(t)) => s <= t,
        (None, Some(_)) => false,
    };
    min_ok && max_ok
}

/// Runs all static checks over a Fermix HIR module and returns a `CheckReport`.
pub fn check_module(module: &Module) -> CheckReport {
    check_module_with_items(module, &[], &[], &[])
}

/// Runs all static checks over an [`ExtendedModule`] (including enums, interfaces, and impls).
pub fn check_extended_module(ext: &ExtendedModule) -> CheckReport {
    check_extended_module_v02(ext, &V02ModuleMeta::default())
}

fn build_subscript_sigs(subscripts: &[SubscriptDef]) -> Vec<FnDef> {
    subscripts
        .iter()
        .map(|sub| FnDef {
            name: sub.name.clone(),
            abi: FnAbi::Fermix,
            params: sub.params.clone(),
            ret_ty: if sub.yield_mode == ParamMode::Inout {
                Type::BorrowedRef {
                    mutable: true,
                    inner: Box::new(sub.yield_ty.clone()),
                }
            } else {
                sub.yield_ty.clone()
            },
            using: sub.using.clone(),
            where_clauses: sub.where_clauses.clone(),
            body: sub.body.clone(),
            span: sub.span.clone(),
        })
        .collect()
}

/// Runs all v0.2 static checks (including `Drop`, `@must_use`, `subscript`/`yield`,
/// and dual-track `static requires`) over an [`ExtendedModule`].
pub fn check_extended_module_v02(ext: &ExtendedModule, meta: &V02ModuleMeta) -> CheckReport {
    let subscript_sigs = build_subscript_sigs(&meta.subscripts);
    let mut checker = Checker::new_v02(
        &ext.module,
        &ext.enums,
        &ext.interfaces,
        &ext.impls,
        meta,
        &subscript_sigs,
    );
    checker.run();
    CheckReport {
        diagnostics: checker.diagnostics,
        contracts: checker.contracts,
        inferred_locals: checker.inferred_locals,
        types_with_drop: checker.types_with_drop,
        drop_schedule: checker.drop_schedule,
    }
}

/// Runs all static checks over a Fermix HIR module together with enum, interface, and impl definitions.
pub fn check_module_with_items(
    module: &Module,
    enums: &[EnumDef],
    interfaces: &[InterfaceDef],
    impls: &[ImplDef],
) -> CheckReport {
    let empty_meta = V02ModuleMeta::default();
    let empty_sigs = Vec::new();
    let mut checker = Checker::new_v02(module, enums, interfaces, impls, &empty_meta, &empty_sigs);
    checker.run();
    CheckReport {
        diagnostics: checker.diagnostics,
        contracts: checker.contracts,
        inferred_locals: checker.inferred_locals,
        types_with_drop: checker.types_with_drop,
        drop_schedule: checker.drop_schedule,
    }
}

struct Checker<'a> {
    module: &'a Module,
    structs: BTreeMap<String, &'a StructDef>,
    enums: BTreeMap<String, &'a EnumDef>,
    interfaces: BTreeMap<String, &'a InterfaceDef>,
    impls: &'a [ImplDef],
    subscripts: &'a [SubscriptDef],
    subscript_sigs: &'a [FnDef],
    must_use_fns: &'a BTreeSet<String>,
    must_use_types: &'a BTreeSet<String>,
    static_contract_clauses: &'a BTreeSet<(String, usize)>,
    trusted_std_fns: &'a BTreeSet<String>,
    trusted_std_types: &'a BTreeSet<String>,
    no_recursion_fns: &'a BTreeSet<String>,
    bitfield_structs: &'a BTreeMap<String, BitfieldStructSpec>,
    mmio_regs: &'a BTreeMap<String, MmioRegSpec>,
    current_mmio_locals: HashMap<String, (MmioAccess, Type)>,
    current_impl_target: Option<String>,
    functions: BTreeMap<String, &'a FnDef>,
    diagnostics: Vec<Diagnostic>,
    contracts: Vec<ContractRecord>,
    inferred_locals: HashMap<(String, String), Type>,
    types_with_drop: BTreeSet<String>,
    drop_schedule: BTreeMap<String, Vec<(String, String)>>,
    current_decl_order: Vec<String>,
    active_subscript: Option<(ParamMode, Type)>,
    subscript_saw_yield: bool,
}

impl<'a> Checker<'a> {
    fn new_v02(
        module: &'a Module,
        enum_defs: &'a [EnumDef],
        interface_defs: &'a [InterfaceDef],
        impls: &'a [ImplDef],
        meta: &'a V02ModuleMeta,
        subscript_sigs: &'a [FnDef],
    ) -> Self {
        let mut structs = BTreeMap::new();
        for s in &module.structs {
            structs.insert(s.name.clone(), s);
        }
        let mut enums = BTreeMap::new();
        for e in enum_defs {
            enums.insert(e.name.clone(), e);
        }
        let mut interfaces = BTreeMap::new();
        for i in interface_defs {
            interfaces.insert(i.name.clone(), i);
        }
        let mut functions = BTreeMap::new();
        for f in &module.functions {
            functions.insert(f.name.clone(), f);
        }
        Self {
            module,
            structs,
            enums,
            interfaces,
            impls,
            subscripts: &meta.subscripts,
            subscript_sigs,
            must_use_fns: &meta.must_use_fns,
            must_use_types: &meta.must_use_types,
            static_contract_clauses: &meta.static_contract_clauses,
            trusted_std_fns: &meta.trusted_std_fns,
            trusted_std_types: &meta.trusted_std_types,
            no_recursion_fns: &meta.no_recursion_fns,
            bitfield_structs: &meta.bitfield_structs,
            mmio_regs: &meta.mmio_regs,
            current_mmio_locals: HashMap::new(),
            current_impl_target: None,
            functions,
            diagnostics: Vec::new(),
            contracts: Vec::new(),
            inferred_locals: HashMap::new(),
            types_with_drop: BTreeSet::new(),
            drop_schedule: BTreeMap::new(),
            current_decl_order: Vec::new(),
            active_subscript: None,
            subscript_saw_yield: false,
        }
    }

    fn record_local_type(&mut self, fn_name: &str, var_name: &str, ty: &Type) {
        if var_name != "_" {
            self.inferred_locals
                .insert((fn_name.to_string(), var_name.to_string()), ty.clone());
        }
    }

    fn run(&mut self) {
        // 1. Validate struct definitions (forbid bare references in fields).
        for s in &self.module.structs {
            self.check_struct(s);
        }

        // 1b. Validate `@bitfield` / `@packed` bitfield layouts and `@mmio` register declarations (#43 P3.2).
        self.check_bitfield_structs();
        self.check_mmio_reg_decls();

        // 2. Validate enum definitions and variant payloads.
        let enum_list: Vec<&'a EnumDef> = self.enums.values().copied().collect();
        for e in enum_list {
            self.check_enum(e);
        }

        // 3. Validate interface definitions and impl blocks.
        let iface_list: Vec<&'a InterfaceDef> = self.interfaces.values().copied().collect();
        for iface in iface_list {
            self.check_interface(iface);
        }
        for imp in self.impls {
            if imp.interface_name == "Drop"
                && (self.structs.contains_key(&imp.target_type)
                    || self.enums.contains_key(&imp.target_type))
            {
                self.types_with_drop.insert(imp.target_type.clone());
            }
        }
        self.compute_transitive_drops();
        for imp in self.impls {
            self.check_impl(imp);
        }
        self.compute_transitive_drops();

        // 4. Validate each function signature and body.
        for f in &self.module.functions {
            self.current_mmio_locals.clear();
            self.check_function(f);
        }

        // 4b. Validate `@no_recursion` call-graph acyclicity (#43 P3.3).
        self.check_no_recursion();

        // 5. Validate each non-escaping `subscript` projection.
        for (idx, sub) in self.subscripts.iter().enumerate() {
            if let Some(sig) = self.subscript_sigs.get(idx) {
                self.check_subscript(sub, sig);
            }
        }
    }

    fn check_bitfield_structs(&mut self) {
        for spec in self.bitfield_structs.values() {
            let Some(total_bits) = unsigned_fixed_bits(&spec.backing_ty) else {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E1006TypeMismatch,
                    spec.span.clone(),
                    format!(
                        "`@bitfield` struct `{}` requires unsigned fixed-width backing type `u8`/`u16`/`u32`/`u64`, found `{}`",
                        spec.struct_name, spec.backing_ty
                    ),
                    "Use `@bitfield(u8)`, `@bitfield(u16)`, `@bitfield(u32)`, or `@bitfield(u64)`.",
                ));
                continue;
            };
            let mut occupied_mask: u64 = 0;
            for f in &spec.fields {
                if f.offset < 0 || f.width <= 0 || f.offset + f.width > total_bits as i64 {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E3003InvalidBufOp,
                        f.span.clone(),
                        format!(
                            "`@bits({}, {})` on `{}.{}` exceeds {total_bits}-bit backing type `{}`",
                            f.offset, f.width, spec.struct_name, f.field_name, spec.backing_ty
                        ),
                        "Bitfield `@bits(offset, width)` must satisfy `offset >= 0`, `width >= 1`, and `offset + width <= bits(T)`.",
                    ));
                    continue;
                }
                let mask: u64 = if f.width == 64 {
                    u64::MAX
                } else {
                    ((1u64 << (f.width as u32)) - 1) << (f.offset as u32)
                };
                if (occupied_mask & mask) != 0 {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E3003InvalidBufOp,
                        f.span.clone(),
                        format!(
                            "`@bits({}, {})` on `{}.{}` overlaps another bitfield",
                            f.offset, f.width, spec.struct_name, f.field_name
                        ),
                        "Bitfield ranges within the same `@bitfield` struct must be disjoint.",
                    ));
                }
                occupied_mask |= mask;
            }
        }
    }

    fn check_mmio_reg_decls(&mut self) {
        for reg in self.mmio_regs.values() {
            if !reg.access_valid {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E1006TypeMismatch,
                    reg.span.clone(),
                    format!(
                        "`@mmio` register `{}` access mode must be `RO`, `WO`, or `RW`",
                        reg.name
                    ),
                    "Declare `@mmio(addr, RO)`, `@mmio(addr, WO)`, or `@mmio(addr, RW)`.",
                ));
            }
            if unsigned_fixed_bits(&reg.val_ty).is_none() {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E1006TypeMismatch,
                    reg.span.clone(),
                    format!(
                        "`@mmio` register `{}` must have fixed-width unsigned type `u8`/`u16`/`u32`/`u64`, found `{}`",
                        reg.name, reg.val_ty
                    ),
                    "Hardware MMIO registers require fixed-width unsigned scalar types.",
                ));
            }
        }
    }

    fn check_no_recursion(&mut self) {
        if self.no_recursion_fns.is_empty() {
            return;
        }
        let mut graph: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for f in &self.module.functions {
            let mut callees = BTreeSet::new();
            if let Some(body) = &f.body {
                collect_direct_callees_stmts(body, &mut callees);
            }
            graph.insert(f.name.as_str(), callees);
        }
        for f in &self.module.functions {
            if !self.no_recursion_fns.contains(&f.name) {
                continue;
            }
            // BFS/DFS from `f.name`'s direct callees to see if `f.name` is reachable.
            let mut visited: BTreeSet<&str> = BTreeSet::new();
            let mut stack: Vec<&str> = graph
                .get(f.name.as_str())
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default();
            let mut recursive = false;
            while let Some(cur) = stack.pop() {
                if cur == f.name.as_str() {
                    recursive = true;
                    break;
                }
                if !visited.insert(cur) {
                    continue;
                }
                if let Some(nexts) = graph.get(cur) {
                    for &n in nexts {
                        stack.push(n);
                    }
                }
            }
            if recursive {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E3004ContractViolated,
                    f.span.clone(),
                    format!(
                        "`@no_recursion` function `{}` participates in a direct or mutual recursion cycle",
                        f.name
                    ),
                    "Functions marked `@no_recursion` must have an acyclic static call graph for bounded stack usage.",
                ));
            }
        }
    }

    fn type_has_drop(&self, ty: &Type) -> bool {
        match ty {
            Type::Struct(n) | Type::Enum(n) => self.types_with_drop.contains(n),
            Type::Array { elem, .. } => self.type_has_drop(elem),
            Type::Fallible { ok, err } => self.type_has_drop(ok) || self.type_has_drop(err),
            _ => false,
        }
    }

    fn compute_transitive_drops(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            for s in &self.module.structs {
                if self.types_with_drop.contains(&s.name) {
                    continue;
                }
                if s.fields.iter().any(|f| self.type_has_drop(&f.ty)) {
                    self.types_with_drop.insert(s.name.clone());
                    changed = true;
                }
            }
            let enum_names: Vec<String> = self.enums.keys().cloned().collect();
            for ename in enum_names {
                if self.types_with_drop.contains(&ename) {
                    continue;
                }
                if let Some(edef) = self.enums.get(&ename)
                    && edef
                        .variants
                        .iter()
                        .any(|v| v.payload.iter().any(|p| self.type_has_drop(p)))
                {
                    self.types_with_drop.insert(ename);
                    changed = true;
                }
            }
        }
    }

    fn is_trusted_std_context(&self, func: &FnDef) -> bool {
        is_std_module_name(&self.module.name)
            || self.trusted_std_fns.contains(&func.name)
            || self
                .current_impl_target
                .as_deref()
                .is_some_and(|t| self.trusted_std_types.contains(t))
            || is_std_source_file(&func.span.file)
    }

    fn check_subscript(&mut self, sub: &'a SubscriptDef, synthetic: &'a FnDef) {
        let Some(body) = &synthetic.body else {
            return;
        };

        let mut vars: BTreeMap<String, VarInfo> = BTreeMap::new();
        let mut env = AbstractEnv::new();
        for param in &synthetic.params {
            self.validate_type_exists(&param.ty, &param.span);
            let (mutable, is_inout_param) = match param.mode {
                ParamMode::Let | ParamMode::Sink => (false, false),
                ParamMode::Inout => (true, true),
            };
            if param.ty.is_int() {
                env.set_interval(param.name.clone(), default_interval_for_type(&param.ty));
            }
            if let Type::Array { len, .. } = &param.ty {
                env.set_interval(
                    format!("{}.len", param.name),
                    Interval::constant(*len as i128),
                );
            } else if matches!(&param.ty, Type::Slice(_)) {
                env.set_interval(format!("{}.len", param.name), Interval::non_negative());
            }
            self.record_local_type(&synthetic.name, &param.name, &param.ty);
            vars.insert(
                param.name.clone(),
                VarInfo {
                    ty: param.ty.clone(),
                    mutable,
                    is_inout_param,
                    ownership: OwnershipState::Initialized,
                    buf_state: None,
                    unhandled_err: None,
                },
            );
        }
        for clause in &synthetic.where_clauses {
            env.assume_predicate(&clause.predicate);
        }

        let prev_sub = self
            .active_subscript
            .replace((sub.yield_mode, sub.yield_ty.clone()));
        self.subscript_saw_yield = false;
        self.current_decl_order.clear();

        let mut fn_ctx = FnContext {
            func: synthetic,
            vars,
            env,
            temp_counter: 0,
            loop_depth: 0,
            raw_mem_depth: 0,
        };
        self.check_stmts(body, &mut fn_ctx);

        if !self.subscript_saw_yield {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1009InvalidYield,
                    sub.span.clone(),
                    format!("subscript `{}` must yield a projected value", sub.name),
                    "Every `subscript` body must execute at least one `yield` expression.",
                )
                .with_suggestion(if sub.yield_mode == ParamMode::Inout {
                    "add `yield inout <place>;` inside the subscript body"
                } else {
                    "add `yield <expr>;` inside the subscript body"
                }),
            );
        }
        self.active_subscript = prev_sub;
    }

    fn check_enum(&mut self, e: &EnumDef) {
        for variant in &e.variants {
            for payload_ty in &variant.payload {
                if payload_ty.contains_bare_ref() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1001StructBareRef,
                            variant.span.clone(),
                            format!(
                                "enum `{}.{}` payload cannot store bare reference type `{payload_ty}`",
                                e.name, variant.name
                            ),
                            "Fermix enforces mutable value semantics; enum payloads must own their data and cannot store bare references.",
                        )
                        .with_suggestion(format!(
                            "replace `{payload_ty}` with an owned value, index, or handle type"
                        )),
                    );
                }
                self.validate_type_exists(payload_ty, &variant.span);
            }
        }
    }

    fn check_interface(&mut self, iface: &InterfaceDef) {
        for method in &iface.methods {
            for p in &method.params {
                self.validate_type_exists(&p.ty, &p.span);
            }
            self.validate_type_exists(&method.ret_ty, &method.span);
        }
    }

    fn check_impl(&mut self, imp: &'a ImplDef) {
        // Built-in `Drop` interface support (ADR-01): works even without explicit `interface Drop`.
        if imp.interface_name == "Drop" && !self.interfaces.contains_key("Drop") {
            let target_ty = if self.structs.contains_key(&imp.target_type) {
                Type::Struct(imp.target_type.clone())
            } else if self.enums.contains_key(&imp.target_type) {
                Type::Enum(imp.target_type.clone())
            } else {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E1005UndefinedSymbol,
                    imp.span.clone(),
                    format!(
                        "undefined target type `{}` in `impl Drop for {}`",
                        imp.target_type, imp.target_type
                    ),
                    "Drop implementation target must be a declared struct or enum.",
                ));
                return;
            };
            let Some(drop_fn) = imp.methods.iter().find(|m| m.name == "drop") else {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E3006MissingInterfaceMethod,
                        imp.span.clone(),
                        format!(
                            "`impl Drop for {}` is missing required method `drop`",
                            imp.target_type
                        ),
                        "Built-in `Drop` requires `fn drop(sink self: Self)`.",
                    )
                    .with_suggestion(format!(
                        "implement `fn drop(sink self: {}) {{ ... }}`",
                        imp.target_type
                    )),
                );
                return;
            };
            let sig_ok = drop_fn.params.len() == 1
                && drop_fn.params[0].mode == ParamMode::Sink
                && drop_fn.params[0].ty == target_ty
                && drop_fn.ret_ty == Type::Unit;
            if !sig_ok {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E3006MissingInterfaceMethod,
                    drop_fn.span.clone(),
                    format!(
                        "`drop` in `impl Drop for {}` must have signature `fn drop(sink self: {})`",
                        imp.target_type, imp.target_type
                    ),
                    "Deterministic `Drop` takes ownership of `self` via `sink` and returns `unit`.",
                ));
            } else {
                self.types_with_drop.insert(imp.target_type.clone());
                let prev_target = self.current_impl_target.replace(imp.target_type.clone());
                self.check_function(drop_fn);
                self.current_impl_target = prev_target;
            }
            return;
        }

        let Some(&iface) = self.interfaces.get(&imp.interface_name) else {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1005UndefinedSymbol,
                    imp.span.clone(),
                    format!("undefined interface `{}`", imp.interface_name),
                    "Implemented interface is not declared in this module.",
                )
                .with_suggestion(format!(
                    "declare `interface {} {{ ... }}` first",
                    imp.interface_name
                )),
            );
            return;
        };

        let target_ty = if self.structs.contains_key(&imp.target_type) {
            Type::Struct(imp.target_type.clone())
        } else if self.enums.contains_key(&imp.target_type) {
            Type::Enum(imp.target_type.clone())
        } else {
            self.diagnostics.push(Diagnostic::error(
                DiagnosticCode::E1005UndefinedSymbol,
                imp.span.clone(),
                format!(
                    "undefined target type `{}` in `impl {} for {}`",
                    imp.target_type, imp.interface_name, imp.target_type
                ),
                "Interface implementation target must be a declared struct or enum.",
            ));
            return;
        };

        let impl_methods: BTreeMap<&str, &'a FnDef> =
            imp.methods.iter().map(|m| (m.name.as_str(), m)).collect();

        for req in &iface.methods {
            let Some(&provided) = impl_methods.get(req.name.as_str()) else {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E3006MissingInterfaceMethod,
                        imp.span.clone(),
                        format!(
                            "`impl {} for {}` is missing required method `{}`",
                            imp.interface_name, imp.target_type, req.name
                        ),
                        "Every method declared in the interface must be implemented with a matching signature.",
                    )
                    .with_related(
                        req.span.clone(),
                        format!("method `{}` required here by interface `{}`", req.name, iface.name),
                    )
                    .with_suggestion(format!(
                        "implement `fn {}(...) -> {}` inside `impl {} for {}`",
                        req.name, req.ret_ty, imp.interface_name, imp.target_type
                    )),
                );
                continue;
            };

            if provided.params.len() != req.params.len() {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E3006MissingInterfaceMethod,
                        provided.span.clone(),
                        format!(
                            "method `{}` in `impl {} for {}` has {} parameter(s), but interface `{}` requires {}",
                            req.name,
                            imp.interface_name,
                            imp.target_type,
                            provided.params.len(),
                            iface.name,
                            req.params.len()
                        ),
                        "Interface implementation method signatures must match the interface declaration.",
                    )
                    .with_related(req.span.clone(), "interface method signature declared here"),
                );
                continue;
            }

            for (idx, (prov_p, req_p)) in provided.params.iter().zip(req.params.iter()).enumerate()
            {
                let ty_matches = prov_p.ty == req_p.ty
                    || (idx == 0
                        && prov_p.name == "self"
                        && matches!(&req_p.ty, Type::Struct(s) if s == "Self")
                        && prov_p.ty == target_ty)
                    || (idx == 0
                        && prov_p.name == "self"
                        && matches!(&req_p.ty, Type::Interface(i) if i == &iface.name)
                        && prov_p.ty == target_ty);

                if prov_p.mode != req_p.mode || !ty_matches {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3006MissingInterfaceMethod,
                            prov_p.span.clone(),
                            format!(
                                "method `{}` parameter #{} in `impl {} for {}` has signature `{} {}`, expected `{} {}`",
                                req.name,
                                idx + 1,
                                imp.interface_name,
                                imp.target_type,
                                prov_p.mode.as_str(),
                                prov_p.ty,
                                req_p.mode.as_str(),
                                req_p.ty
                            ),
                            "Interface implementation parameter mode and type must match the interface signature.",
                        )
                        .with_related(req_p.span.clone(), "expected parameter declared here"),
                    );
                }
            }

            let ret_matches = provided.ret_ty == req.ret_ty
                || (matches!(&req.ret_ty, Type::Struct(s) if s == "Self")
                    && provided.ret_ty == target_ty);
            if !ret_matches {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E3006MissingInterfaceMethod,
                        provided.span.clone(),
                        format!(
                            "method `{}` in `impl {} for {}` returns `{}`, but interface `{}` requires `{}`",
                            req.name,
                            imp.interface_name,
                            imp.target_type,
                            provided.ret_ty,
                            iface.name,
                            req.ret_ty
                        ),
                        "Interface implementation return type must match the interface signature.",
                    )
                    .with_related(req.span.clone(), "expected return type declared here"),
                );
            }
        }

        if imp.interface_name == "Drop" {
            self.types_with_drop.insert(imp.target_type.clone());
        }
        let prev_target = self.current_impl_target.replace(imp.target_type.clone());
        for method in &imp.methods {
            self.check_function(method);
        }
        self.current_impl_target = prev_target;
    }

    fn check_struct(&mut self, s: &StructDef) {
        for field in &s.fields {
            if field.ty.contains_bare_ref() {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E1001StructBareRef,
                        field.span.clone(),
                        format!(
                            "struct `{}` field `{}` cannot store bare reference type `{}`",
                            s.name, field.name, field.ty
                        ),
                        "Fermix enforces mutable value semantics; structs must own their data and cannot store bare references.",
                    )
                    .with_suggestion(format!(
                        "replace `{}` with an owned value, index, or handle type",
                        field.ty
                    )),
                );
            }
            self.validate_type_exists(&field.ty, &field.span);
        }
    }

    fn validate_type_exists(&mut self, ty: &Type, span: &Span) {
        match ty {
            Type::Struct(name) => {
                if name != "Self"
                    && !self.structs.contains_key(name)
                    && !self.enums.contains_key(name)
                    && !self.interfaces.contains_key(name)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            span.clone(),
                            format!("undefined struct type `{name}`"),
                            "Referenced struct type is not declared in this module.",
                        )
                        .with_suggestion(format!(
                            "declare `struct {name} {{ ... }}` or check the spelling"
                        )),
                    );
                }
            }
            Type::Enum(name) => {
                if !self.enums.contains_key(name) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            span.clone(),
                            format!("undefined enum type `{name}`"),
                            "Referenced enum type is not declared in this module.",
                        )
                        .with_suggestion(format!(
                            "declare `enum {name} {{ ... }}` or check the spelling"
                        )),
                    );
                }
            }
            Type::Interface(name) => {
                if !self.interfaces.contains_key(name) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            span.clone(),
                            format!("undefined interface type `{name}`"),
                            "Referenced interface type is not declared in this module.",
                        )
                        .with_suggestion(format!(
                            "declare `interface {name} {{ ... }}` or check the spelling"
                        )),
                    );
                }
            }
            Type::Slice(inner)
            | Type::Array { elem: inner, .. }
            | Type::UninitBuf { elem: inner, .. }
            | Type::BorrowedRef { inner, .. }
            | Type::RawPtr { inner, .. } => {
                self.validate_type_exists(inner, span);
            }
            Type::Fallible { ok, err } => {
                self.validate_type_exists(ok, span);
                self.validate_type_exists(err, span);
            }
            Type::FnPtr { params, ret_ty } => {
                for (_, pty) in params {
                    self.validate_type_exists(pty, span);
                }
                self.validate_type_exists(ret_ty, span);
            }
            _ => {}
        }
    }

    fn find_resilient_struct(&self, ty: &Type) -> Option<String> {
        let mut visited = BTreeSet::new();
        self.find_resilient_struct_inner(ty, &mut visited)
    }

    fn find_resilient_struct_inner(
        &self,
        ty: &Type,
        visited: &mut BTreeSet<String>,
    ) -> Option<String> {
        match ty {
            Type::Struct(name) => {
                if !visited.insert(name.clone()) {
                    return None;
                }
                if let Some(sdef) = self.structs.get(name) {
                    if sdef.is_resilient {
                        return Some(sdef.name.clone());
                    }
                    for f in &sdef.fields {
                        if let Some(found) = self.find_resilient_struct_inner(&f.ty, visited) {
                            return Some(found);
                        }
                    }
                }
                None
            }
            Type::Array { elem, .. } => self.find_resilient_struct_inner(elem, visited),
            _ => None,
        }
    }

    fn check_function(&mut self, func: &'a FnDef) {
        // Forbid returning bare / inout references.
        if func.ret_ty.contains_bare_ref() {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1004InoutEscape,
                    func.span.clone(),
                    format!(
                        "function `{}` cannot return reference type `{}`",
                        func.name, func.ret_ty
                    ),
                    "`inout` and bare references are strictly local and cannot escape via function return values.",
                )
                .with_suggestion("return an owned value instead of a reference"),
            );
        }
        self.validate_type_exists(&func.ret_ty, &func.span);
        for p in &func.params {
            self.validate_type_exists(&p.ty, &p.span);
            self.record_local_type(&func.name, &p.name, &p.ty);
        }

        // C ABI boundary safety check: forbid passing/returning resilient structs by value.
        if matches!(func.abi, FnAbi::ExternC | FnAbi::ExportC) {
            let abi_label = match func.abi {
                FnAbi::ExternC => "extern \"C\"",
                FnAbi::ExportC => "export \"C\"",
                FnAbi::Fermix => unreachable!(),
            };
            for p in &func.params {
                if p.mode != ParamMode::Inout
                    && let Some(resilient_name) = self.find_resilient_struct(&p.ty)
                {
                    self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E4001ResilientAcrossCAbi,
                                p.span.clone(),
                                format!(
                                    "cannot pass resilient struct `{resilient_name}` by value in `{abi_label}` function `{}` (parameter `{}`)",
                                    func.name, p.name
                                ),
                                "Only `frozen` structs and primitive types may cross the C ABI boundary by value.",
                            )
                            .with_suggestion(format!(
                                "mark `{resilient_name}` as `frozen struct` or pass it indirectly (e.g. via `inout` or opaque handle)"
                            )),
                        );
                }
            }
            if let Some(resilient_name) = self.find_resilient_struct(&func.ret_ty) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E4001ResilientAcrossCAbi,
                        func.span.clone(),
                        format!(
                            "cannot return resilient struct `{resilient_name}` by value from `{abi_label}` function `{}`",
                            func.name
                        ),
                        "Only `frozen` structs and primitive types may cross the C ABI boundary by value.",
                    )
                    .with_suggestion(format!(
                        "mark `{resilient_name}` as `frozen struct` before returning it across C ABI"
                    )),
                );
            }
        }

        let Some(body) = &func.body else {
            return;
        };

        let mut vars: BTreeMap<String, VarInfo> = BTreeMap::new();
        let mut env = AbstractEnv::new();

        for param in &func.params {
            let (mutable, is_inout_param) = match param.mode {
                ParamMode::Let => (false, false),
                ParamMode::Inout => (true, true),
                ParamMode::Sink => (true, false),
            };
            let buf_state = match &param.ty {
                Type::UninitBuf { len, .. } => {
                    if let Some(n) = len {
                        env.set_interval(
                            format!("{}.len", param.name),
                            Interval::constant(*n as i128),
                        );
                    } else {
                        env.set_interval(format!("{}.len", param.name), Interval::non_negative());
                    }
                    Some(BufState::new_uninit(*len))
                }
                Type::Slice(_) => {
                    env.set_interval(format!("{}.len", param.name), Interval::non_negative());
                    None
                }
                Type::Array { len, .. } => {
                    env.set_interval(
                        format!("{}.len", param.name),
                        Interval::constant(*len as i128),
                    );
                    None
                }
                _ => None,
            };

            if param.ty.is_int() {
                env.set_interval(param.name.clone(), default_interval_for_type(&param.ty));
            }

            vars.insert(
                param.name.clone(),
                VarInfo {
                    ty: param.ty.clone(),
                    mutable,
                    is_inout_param,
                    ownership: OwnershipState::Initialized,
                    buf_state,
                    unhandled_err: None,
                },
            );
        }

        // Assume function `where` preconditions inside the function body.
        for clause in &func.where_clauses {
            env.assume_predicate(&clause.predicate);
        }

        let mut fn_ctx = FnContext {
            func,
            vars,
            env,
            temp_counter: 0,
            loop_depth: 0,
            raw_mem_depth: 0,
        };
        self.active_subscript = None;
        self.current_decl_order.clear();

        self.check_stmts(body, &mut fn_ctx);

        // Record deterministic LIFO drop schedule for live local bindings whose types implement `Drop` (ADR-01).
        let mut drops = Vec::new();
        for var_name in self.current_decl_order.iter().rev() {
            if let Some(info) = fn_ctx.vars.get(var_name)
                && matches!(info.ownership, OwnershipState::Initialized)
                && let Type::Struct(ty_name) | Type::Enum(ty_name) = &info.ty
                && self.types_with_drop.contains(ty_name)
            {
                drops.push((var_name.clone(), ty_name.clone()));
            }
        }
        if !drops.is_empty() {
            self.drop_schedule.insert(func.name.clone(), drops);
        }

        // Check for any fallible local bindings that were never handled or propagated.
        let unhandled: Vec<(String, Span)> = fn_ctx
            .vars
            .iter()
            .filter_map(|(name, info)| info.unhandled_err.clone().map(|sp| (name.clone(), sp)))
            .collect();
        for (name, span) in unhandled {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E2002UnhandledError,
                    span,
                    format!("unhandled fallible binding `{name}` dropped at end of scope"),
                    "Values of fallible type `T ! E` must be propagated with `try` or handled with `catch`.",
                )
                .with_suggestion(format!("use `try {name}` or `catch {name} {{ err => ... }}`")),
            );
        }
    }

    fn check_stmts(&mut self, stmts: &[Stmt], ctx: &mut FnContext<'a>) {
        for stmt in stmts {
            self.check_stmt(stmt, ctx);
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt, ctx: &mut FnContext<'a>) {
        match stmt {
            Stmt::Let {
                name,
                mutable,
                ty,
                value,
                span,
            } => {
                // Reject capturing an `inout` borrow into a local binding.
                if matches!(value, Expr::BorrowInout { .. }) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1004InoutEscape,
                            span.clone(),
                            format!("cannot store `inout` borrow in binding `{name}`"),
                            "`inout` borrows are restricted to call-site arguments and cannot escape into local bindings.",
                        )
                        .with_suggestion("pass `inout` directly at the call site instead of binding it"),
                    );
                }

                let res = self.check_expr(value, ctx);
                self.consume_if_move_only(value, &res.ty, span, ctx);

                if !matches!(value, Expr::BorrowInout { .. }) && res.ty.contains_bare_ref() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1004InoutEscape,
                            span.clone(),
                            format!(
                                "cannot store non-escaping borrowed projection `{}` in binding `{name}`",
                                res.ty
                            ),
                            "`inout` borrows and `-> inout` subscript projections cannot escape into local bindings.",
                        )
                        .with_suggestion("use the projected element directly in an expression instead of binding the reference"),
                    );
                }

                if let Some(expected_ty) = ty {
                    self.validate_type_exists(expected_ty, span);
                    if expected_ty.contains_bare_ref() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1004InoutEscape,
                                span.clone(),
                                format!("binding `{name}` cannot have bare reference type `{expected_ty}`"),
                                "`inout` and bare references cannot be stored in local bindings.",
                            )
                            .with_suggestion("use an owned value type instead"),
                        );
                    }
                    if !expr_compatible_with_type(expected_ty, &res) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "type mismatch in `let {name}`: expected `{expected_ty}`, found `{}`",
                                    res.ty
                                ),
                                "Binding initializer type does not match its declared annotation.",
                            )
                            .with_suggestion(format!("change the annotation to `{}` or adjust the initializer", res.ty)),
                        );
                    }
                }

                let final_ty = ty.clone().unwrap_or(res.ty.clone());

                // Reject discarding a fallible value via `let _ = fallible_call()`.
                if name == "_" {
                    if let Type::Fallible { ok, err } = &final_ty {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E2002UnhandledError,
                                span.clone(),
                                format!("cannot discard fallible value of type `{ok} ! {err}` with `_`"),
                                "Fermix requires every `! Err` value to be explicitly propagated or handled.",
                            )
                            .with_suggestion("propagate with `try` or handle with `catch`"),
                        );
                    }
                    return;
                }

                let buf_state = match (&final_ty, res.fresh_uninit_buf) {
                    (Type::UninitBuf { len, .. }, _) => {
                        if let Some(n) = len {
                            ctx.env.set_interval(
                                format!("{name}.len"),
                                Interval::constant(*n as i128),
                            );
                        } else {
                            ctx.env
                                .set_interval(format!("{name}.len"), Interval::non_negative());
                        }
                        Some(BufState::new_uninit(*len))
                    }
                    (Type::Slice(_), _) => {
                        if let Some(n) = res.fresh_slice_len {
                            ctx.env
                                .set_interval(format!("{name}.len"), Interval::constant(n as i128));
                        } else {
                            ctx.env
                                .set_interval(format!("{name}.len"), Interval::non_negative());
                        }
                        None
                    }
                    (Type::Array { len, .. }, _) => {
                        ctx.env
                            .set_interval(format!("{name}.len"), Interval::constant(*len as i128));
                        None
                    }
                    _ => None,
                };

                if final_ty.is_int() {
                    ctx.env.set_interval(
                        name.clone(),
                        res.interval.meet(default_interval_for_type(&final_ty)),
                    );
                }

                let unhandled_err = if matches!(final_ty, Type::Fallible { .. }) {
                    Some(span.clone())
                } else {
                    None
                };

                self.record_local_type(&ctx.func.name, name, &final_ty);
                if name != "_" && !self.current_decl_order.contains(name) {
                    self.current_decl_order.push(name.clone());
                }

                if let Expr::MmioIntrinsic {
                    kind:
                        MmioIntrinsicKind::Bind {
                            val_ty,
                            access: Some(acc),
                            ..
                        },
                    ..
                } = value
                {
                    self.current_mmio_locals
                        .insert(name.clone(), (*acc, val_ty.clone()));
                }

                ctx.vars.insert(
                    name.clone(),
                    VarInfo {
                        ty: final_ty,
                        mutable: *mutable,
                        is_inout_param: false,
                        ownership: OwnershipState::Initialized,
                        buf_state,
                        unhandled_err,
                    },
                );
            }

            Stmt::Assign { place, value, span } => {
                if matches!(value, Expr::BorrowInout { .. }) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1004InoutEscape,
                            span.clone(),
                            format!("cannot assign `inout` borrow to `{}`", place.display_path()),
                            "`inout` borrows cannot escape into variables or struct fields.",
                        )
                        .with_suggestion("assign an owned value instead of an `inout` reference"),
                    );
                }

                let val_res = self.check_expr(value, ctx);
                self.consume_if_move_only(value, &val_res.ty, span, ctx);

                let Some(root_info) = ctx.vars.get(&place.root).cloned() else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            place.span.clone(),
                            format!("undefined variable `{}`", place.root),
                            "Cannot assign to a variable that has not been declared.",
                        )
                        .with_suggestion(format!("declare `var {} = ...;` first", place.root)),
                    );
                    return;
                };

                if !root_info.mutable {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            format!(
                                "cannot assign to immutable binding `{}`",
                                place.display_path()
                            ),
                            "Only `var` bindings and `inout` parameters can be mutated.",
                        )
                        .with_suggestion(format!(
                            "declare `{}` as `var {}`",
                            place.root, place.root
                        )),
                    );
                }

                // Field assignment requires the root to be currently initialized (not moved).
                if !place.fields.is_empty()
                    && let OwnershipState::Moved { moved_at } = &root_info.ownership
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1002UseAfterMove,
                            place.span.clone(),
                            format!(
                                "cannot assign to field `{}` of moved value `{}`",
                                place.display_path(),
                                place.root
                            ),
                            "Value was previously consumed by `sink` and cannot be mutated partially.",
                        )
                        .with_related(moved_at.clone(), format!("`{}` was moved here", place.root))
                        .with_suggestion(format!("re-assign the whole variable `{}` before accessing fields", place.root)),
                    );
                }

                if let Some(target_ty) =
                    self.resolve_place_type(&root_info.ty, &place.fields, &place.span)
                    && !expr_compatible_with_type(&target_ty, &val_res)
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!(
                            "cannot assign `{}` to `{}` of type `{target_ty}`",
                            val_res.ty,
                            place.display_path()
                        ),
                        "Assignment value type must match the target place type.",
                    ));
                }

                // Whole-variable reassignment restores ownership & updates intervals / buffer state.
                if place.fields.is_empty() {
                    if let Some(info) = ctx.vars.get_mut(&place.root) {
                        info.ownership = OwnershipState::Initialized;
                        info.unhandled_err = if matches!(val_res.ty, Type::Fallible { .. }) {
                            Some(span.clone())
                        } else {
                            None
                        };
                        if let Type::UninitBuf { len, .. } = &val_res.ty {
                            info.buf_state = Some(BufState::new_uninit(*len));
                        }
                    }
                    if val_res.ty.is_int() {
                        ctx.env.set_interval(place.root.clone(), val_res.interval);
                    }
                }
            }

            Stmt::IndexAssign {
                target,
                index,
                value,
                span,
            } => {
                if matches!(value, Expr::BorrowInout { .. }) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1004InoutEscape,
                            span.clone(),
                            "cannot assign `inout` borrow to indexed element",
                            "`inout` borrows cannot escape into array or slice elements.",
                        )
                        .with_suggestion("assign an owned value instead of an `inout` reference"),
                    );
                }

                if let Some(root_place) = extract_root_place(target) {
                    if let Some(root_info) = ctx.vars.get(&root_place.root)
                        && !root_info.mutable
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1008ImmutableMutation,
                                span.clone(),
                                format!(
                                    "cannot assign to element of immutable binding `{}`",
                                    root_place.display_path()
                                ),
                                "Only `var` bindings and `inout` parameters can be mutated.",
                            )
                            .with_suggestion(format!(
                                "declare `{}` as `var {}` or pass it as `inout`",
                                root_place.root, root_place.root
                            )),
                        );
                    }
                } else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            "cannot assign to indexed element of non-place expression",
                            "Indexed assignment requires a mutable binding (`var`) or `inout` parameter.",
                        )
                        .with_suggestion("bind the array to a `var` variable first"),
                    );
                }

                let target_res = self.check_expr(target, ctx);
                let idx_res = self.check_expr(index, ctx);
                let val_res = self.check_expr(value, ctx);
                self.consume_if_move_only(value, &val_res.ty, span, ctx);

                if !idx_res.ty.is_int() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        index.span().clone(),
                        format!("index must be an integer, found `{}`", idx_res.ty),
                        "Array and slice indexing requires an integer index.",
                    ));
                }

                if let Some(max_i) = idx_res.interval.max
                    && max_i < 0
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E3003InvalidBufOp,
                        index.span().clone(),
                        "negative index in indexed assignment",
                        "Index is statically proven negative.",
                    ));
                }

                match &target_res.ty {
                    Type::Array { elem, len } => {
                        if let Some(min_i) = idx_res.interval.min
                            && min_i >= *len as i128
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                index.span().clone(),
                                format!("out-of-bounds index assignment on array of length {len}"),
                                format!(
                                    "Index interval {} is >= array length {len}.",
                                    idx_res.interval
                                ),
                            ));
                        }
                        if !expr_compatible_with_type(elem, &val_res) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "cannot assign `{}` to array element of type `{elem}`",
                                    val_res.ty
                                ),
                                "Assigned value type must match the array element type.",
                            ));
                        }
                    }
                    Type::Slice(elem) => {
                        if let Expr::Place(p) = target
                            && p.fields.is_empty()
                            && let Some(len_const) =
                                ctx.env.get_interval(&format!("{}.len", p.root)).as_const()
                            && let Some(min_i) = idx_res.interval.min
                            && min_i >= len_const
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                index.span().clone(),
                                format!(
                                    "out-of-bounds index assignment on `{}` of length {len_const}",
                                    p.root
                                ),
                                format!(
                                    "Index interval {} is >= slice length {len_const}.",
                                    idx_res.interval
                                ),
                            ));
                        }
                        if !expr_compatible_with_type(elem, &val_res) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "cannot assign `{}` to slice element of type `{elem}`",
                                    val_res.ty
                                ),
                                "Assigned value type must match the slice element type.",
                            ));
                        }
                    }
                    Type::Never => {}
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!("cannot index-assign into non-array/slice type `{other}`"),
                            "Indexed assignment is only supported on arrays and slices.",
                        ));
                    }
                }
            }

            Stmt::Expr { expr, span } => {
                let res = self.check_expr(expr, ctx);
                if let Type::Fallible { ok, err } = res.ty {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2002UnhandledError,
                            span.clone(),
                            format!("unhandled fallible result `{ok} ! {err}` discarded"),
                            "Fermix forbids silently discarding `! Err` values from expression statements.",
                        )
                        .with_suggestion("propagate with `try <expr>` or handle with `catch <expr> { err => ... }`"),
                    );
                } else if let Expr::Call { callee, .. } = expr
                    && self.must_use_fns.contains(callee)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2005UnusedMustUse,
                            span.clone(),
                            format!("unused `@must_use` return value from `{callee}`"),
                            "Functions annotated with `@must_use` return values that must be bound, returned, or explicitly consumed.",
                        )
                        .with_suggestion(format!("bind the result with `let _res = {callee}(...);`")),
                    );
                } else if let Type::Struct(ty_name) | Type::Enum(ty_name) = &res.ty
                    && self.must_use_types.contains(ty_name)
                {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2005UnusedMustUse,
                            span.clone(),
                            format!("unused `@must_use` value of type `{ty_name}`"),
                            "Types annotated with `@must_use` cannot be silently discarded.",
                        )
                        .with_suggestion("bind or consume the value instead of discarding it"),
                    );
                }
            }

            Stmt::If {
                cond,
                then_branch,
                else_branch,
                span,
            } => {
                let cond_res = self.check_expr(cond, ctx);
                if !types_compatible(&Type::Bool, &cond_res.ty) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!("`if` condition must be `bool`, found `{}`", cond_res.ty),
                        "Branch conditions require a boolean expression.",
                    ));
                }

                let pred_opt = expr_to_predicate(cond);
                let base_vars = ctx.vars.clone();
                let base_env = ctx.env.clone();

                // Then branch
                let mut then_ctx = FnContext {
                    func: ctx.func,
                    vars: base_vars.clone(),
                    env: base_env.clone(),
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                if let Some(ref pred) = pred_opt {
                    assume_predicate_refined(&mut then_ctx.env, pred);
                }
                self.check_stmts(then_branch, &mut then_ctx);

                // Else branch
                let mut else_ctx = FnContext {
                    func: ctx.func,
                    vars: base_vars,
                    env: base_env,
                    temp_counter: then_ctx.temp_counter,
                    loop_depth: ctx.loop_depth,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                if let Some(ref pred) = pred_opt
                    && let Some(neg_pred) = negate_predicate(pred)
                {
                    assume_predicate_refined(&mut else_ctx.env, &neg_pred);
                }
                self.check_stmts(else_branch, &mut else_ctx);

                // Merge branch states back into `ctx` for variables that existed before the `if`.
                // If one branch unconditionally terminates (return/fail/break/continue), execution
                // after the `if` can only arrive via the surviving branch, so propagate its
                // narrowed environment directly instead of joining with the unreachable branch.
                let then_terminates = block_always_terminates(then_branch);
                let else_terminates = block_always_terminates(else_branch);

                ctx.temp_counter = else_ctx.temp_counter;
                match (then_terminates, else_terminates) {
                    (true, false) => {
                        ctx.env = else_ctx.env;
                    }
                    (false, true) => {
                        ctx.env = then_ctx.env;
                    }
                    _ => {
                        ctx.env = then_ctx.env.join(&else_ctx.env);
                    }
                }

                let existing_keys: Vec<String> = ctx.vars.keys().cloned().collect();
                for k in existing_keys {
                    if let (Some(t_info), Some(e_info)) =
                        (then_ctx.vars.get(&k), else_ctx.vars.get(&k))
                    {
                        let (merged_ownership, merged_buf) =
                            match (then_terminates, else_terminates) {
                                (true, false) => {
                                    (e_info.ownership.clone(), e_info.buf_state.clone())
                                }
                                (false, true) => {
                                    (t_info.ownership.clone(), t_info.buf_state.clone())
                                }
                                _ => {
                                    let merged_ownership =
                                        match (&t_info.ownership, &e_info.ownership) {
                                            (OwnershipState::Moved { moved_at }, _) => {
                                                OwnershipState::Moved {
                                                    moved_at: moved_at.clone(),
                                                }
                                            }
                                            (_, OwnershipState::Moved { moved_at }) => {
                                                OwnershipState::Moved {
                                                    moved_at: moved_at.clone(),
                                                }
                                            }
                                            (
                                                OwnershipState::Initialized,
                                                OwnershipState::Initialized,
                                            ) => OwnershipState::Initialized,
                                        };
                                    let merged_buf = match (&t_info.buf_state, &e_info.buf_state) {
                                        (Some(a), Some(b)) => Some(a.join(b)),
                                        _ => t_info.buf_state.clone(),
                                    };
                                    (merged_ownership, merged_buf)
                                }
                            };
                        let merged_unhandled = t_info
                            .unhandled_err
                            .clone()
                            .or_else(|| e_info.unhandled_err.clone());

                        if let Some(dst) = ctx.vars.get_mut(&k) {
                            dst.ownership = merged_ownership;
                            dst.buf_state = merged_buf;
                            dst.unhandled_err = merged_unhandled;
                        }
                    }
                }
            }

            Stmt::Return { value, span } => match value {
                None => {
                    if !types_compatible(&ctx.func.ret_ty, &Type::Unit) {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "empty `return` in function `{}` returning `{}`",
                                ctx.func.name, ctx.func.ret_ty
                            ),
                            "Function signature requires a non-unit return value.",
                        ));
                    }
                }
                Some(expr) => {
                    if matches!(expr, Expr::BorrowInout { .. }) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1004InoutEscape,
                                span.clone(),
                                "cannot return an `inout` borrow from a function",
                                "`inout` references are strictly local to the caller's scope and cannot escape via `return`.",
                            )
                            .with_suggestion("return an owned value instead of borrowing `inout`"),
                        );
                    }
                    // If returning a local fallible variable directly, mark it handled.
                    if let Expr::Place(p) = expr
                        && p.fields.is_empty()
                        && let Some(info) = ctx.vars.get_mut(&p.root)
                    {
                        info.unhandled_err = None;
                    }
                    let res = self.check_expr(expr, ctx);
                    self.consume_if_move_only(expr, &res.ty, span, ctx);
                    if res.ty.contains_bare_ref() {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1004InoutEscape,
                            span.clone(),
                            format!("cannot return value containing bare reference `{}`", res.ty),
                            "Bare references cannot escape a function boundary.",
                        ));
                    } else if !expr_compatible_with_type(&ctx.func.ret_ty, &res) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "return type mismatch in `{}`: expected `{}`, found `{}`",
                                    ctx.func.name, ctx.func.ret_ty, res.ty
                                ),
                                "Returned expression type does not match the function return signature.",
                            ),
                        );
                    }
                }
            },

            Stmt::BoundedLoop {
                max_iters,
                body,
                span,
            } => {
                if let Some(mexpr) = max_iters {
                    let mres = self.check_expr(mexpr, ctx);
                    let valid_bound = mres.ty.is_int()
                        && matches!(
                            (mres.interval.min, mres.interval.max),
                            (Some(lo), Some(hi)) if lo == hi && lo > 0
                        );
                    if !valid_bound {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E3003InvalidBufOp,
                            mexpr.span().clone(),
                            "`loop(max = N)` requires a positive compile-time constant integer `N > 0`",
                            "Bounded loops must specify a strictly positive constant upper bound.",
                        ));
                    }
                }
                let pre_loop_vars = ctx.vars.clone();
                let mut mutated = BTreeSet::new();
                collect_mutated_vars(body, &mut mutated);
                let mut body_env = ctx.env.clone();
                for var_name in &mutated {
                    if let Some(info) = ctx.vars.get(var_name)
                        && info.ty.is_int()
                    {
                        body_env
                            .set_interval(var_name.clone(), default_interval_for_type(&info.ty));
                    }
                }
                let mut body_ctx = FnContext {
                    func: ctx.func,
                    vars: ctx.vars.clone(),
                    env: body_env,
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth + 1,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                self.check_stmts(body, &mut body_ctx);
                ctx.temp_counter = body_ctx.temp_counter;
                for (k, pre_info) in &pre_loop_vars {
                    if let Some(post_info) = body_ctx.vars.get(k) {
                        if matches!(pre_info.ownership, OwnershipState::Initialized)
                            && let OwnershipState::Moved { moved_at } = &post_info.ownership
                        {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1002UseAfterMove,
                                    moved_at.clone(),
                                    format!(
                                        "variable `{k}` moved inside loop body would be used after move on the next iteration"
                                    ),
                                    "Outer variables moved inside a loop cannot be reused across iterations.",
                                )
                                .with_related(span.clone(), "enclosing `loop` starts here"),
                            );
                        }
                        if let Some(info) = ctx.vars.get_mut(k) {
                            info.ownership = post_info.ownership.clone();
                        }
                    }
                }
                for var_name in &mutated {
                    if let Some(info) = ctx.vars.get(var_name)
                        && info.ty.is_int()
                    {
                        ctx.env
                            .set_interval(var_name.clone(), default_interval_for_type(&info.ty));
                    }
                }
            }

            Stmt::While { cond, body, span } => {
                let pre_loop_vars = ctx.vars.clone();

                let cond_res = self.check_expr(cond, ctx);
                if !types_compatible(&Type::Bool, &cond_res.ty) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!("`while` condition must be `bool`, found `{}`", cond_res.ty),
                        "Loop conditions require a boolean expression.",
                    ));
                }

                let mut mutated = BTreeSet::new();
                collect_mutated_vars(body, &mut mutated);

                let pred_opt = expr_to_predicate(cond);
                let mut body_env = ctx.env.clone();
                for var_name in &mutated {
                    if let Some(info) = ctx.vars.get(var_name)
                        && info.ty.is_int()
                    {
                        body_env
                            .set_interval(var_name.clone(), default_interval_for_type(&info.ty));
                    }
                }
                if let Some(ref pred) = pred_opt {
                    body_env.assume_predicate(pred);
                }

                let mut body_ctx = FnContext {
                    func: ctx.func,
                    vars: ctx.vars.clone(),
                    env: body_env,
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth + 1,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                self.check_stmts(body, &mut body_ctx);
                ctx.temp_counter = body_ctx.temp_counter;

                // Report any unhandled fallible bindings declared inside the loop body.
                let loop_unhandled: Vec<(String, Span)> = body_ctx
                    .vars
                    .iter()
                    .filter(|(k, _)| !pre_loop_vars.contains_key(*k))
                    .filter_map(|(k, info)| info.unhandled_err.clone().map(|sp| (k.clone(), sp)))
                    .collect();
                for (name, err_span) in loop_unhandled {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2002UnhandledError,
                            err_span,
                            format!("unhandled fallible binding `{name}` dropped at end of loop iteration"),
                            "Values of fallible type `T ! E` must be propagated with `try` or handled with `catch`.",
                        )
                        .with_suggestion(format!("use `try {name}` or `catch {name} {{ err => ... }}`")),
                    );
                }

                // Detect cross-iteration moves of outer variables and merge state back.
                for (k, pre_info) in &pre_loop_vars {
                    if let Some(post_info) = body_ctx.vars.get(k) {
                        if matches!(pre_info.ownership, OwnershipState::Initialized)
                            && let OwnershipState::Moved { moved_at } = &post_info.ownership
                        {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1002UseAfterMove,
                                    moved_at.clone(),
                                    format!(
                                        "use of moved value `{k}` across `while` loop iterations"
                                    ),
                                    format!(
                                        "`{k}` is declared outside the `while` loop and moved via `sink` without being re-initialized before the next iteration."
                                    ),
                                )
                                .with_related(span.clone(), "loop starts here")
                                .with_suggestion(format!(
                                    "pass `{k}` by `let`/`inout`, re-initialize `{k}` in each iteration, or declare it inside the loop"
                                )),
                            );
                        }

                        if let Some(dst) = ctx.vars.get_mut(k) {
                            if let OwnershipState::Moved { moved_at } = &post_info.ownership {
                                dst.ownership = OwnershipState::Moved {
                                    moved_at: moved_at.clone(),
                                };
                            }
                            dst.buf_state = match (&pre_info.buf_state, &post_info.buf_state) {
                                (Some(a), Some(b)) => Some(a.join(b)),
                                _ => pre_info.buf_state.clone(),
                            };
                            dst.unhandled_err = pre_info
                                .unhandled_err
                                .clone()
                                .or_else(|| post_info.unhandled_err.clone());
                        }
                    }
                }

                // After loop exit, mutated variables may have changed and `!cond` holds.
                for var_name in &mutated {
                    if let Some(info) = ctx.vars.get(var_name)
                        && info.ty.is_int()
                    {
                        ctx.env
                            .set_interval(var_name.clone(), default_interval_for_type(&info.ty));
                    }
                }
                if !stmts_contain_break(body)
                    && let Some(ref pred) = pred_opt
                    && let Some(neg_pred) = negate_predicate(pred)
                {
                    ctx.env.assume_predicate(&neg_pred);
                }
            }

            Stmt::ForRange {
                var,
                start,
                end,
                body,
                span,
            } => {
                let start_res = self.check_expr(start, ctx);
                let end_res = self.check_expr(end, ctx);

                if !start_res.ty.is_int() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        start.span().clone(),
                        format!(
                            "`for` range start must be an integer, found `{}`",
                            start_res.ty
                        ),
                        "Range bounds in `for` loops require integer expressions.",
                    ));
                }
                if !end_res.ty.is_int() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        end.span().clone(),
                        format!("`for` range end must be an integer, found `{}`", end_res.ty),
                        "Range bounds in `for` loops require integer expressions.",
                    ));
                } else if start_res.ty.is_int() && !types_compatible(&start_res.ty, &end_res.ty) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "`for` range bounds must have matching integer types, found `{}` and `{}`",
                                start_res.ty, end_res.ty
                            ),
                            "Start and end expressions of a range must share the same integer type.",
                        ),
                    );
                }

                let var_ty = if start_res.ty.is_int() {
                    start_res.ty.clone()
                } else if end_res.ty.is_int() {
                    end_res.ty.clone()
                } else {
                    Type::I64
                };
                self.record_local_type(&ctx.func.name, var, &var_ty);

                let pre_loop_vars = ctx.vars.clone();
                let mut mutated = BTreeSet::new();
                collect_mutated_vars(body, &mut mutated);

                let mut body_env = ctx.env.clone();
                for var_name in &mutated {
                    if var_name != var
                        && let Some(info) = ctx.vars.get(var_name)
                        && info.ty.is_int()
                    {
                        body_env
                            .set_interval(var_name.clone(), default_interval_for_type(&info.ty));
                    }
                }

                let mut body_vars = ctx.vars.clone();
                if var != "_" {
                    let range_interval = Interval {
                        min: start_res.interval.min,
                        max: end_res.interval.max.map(|m| m.saturating_sub(1)),
                    }
                    .meet(default_interval_for_type(&var_ty));
                    body_env.set_interval(var.clone(), range_interval);

                    if let Some(start_term) = expr_to_term(start) {
                        body_env.assume_predicate(&Predicate::Cmp {
                            op: CmpOp::Ge,
                            lhs: ContractTerm::Var(var.clone()),
                            rhs: start_term,
                        });
                    }
                    if let Some(end_term) = expr_to_term(end) {
                        body_env.assume_predicate(&Predicate::Cmp {
                            op: CmpOp::Lt,
                            lhs: ContractTerm::Var(var.clone()),
                            rhs: end_term,
                        });
                    }

                    body_vars.insert(
                        var.clone(),
                        VarInfo {
                            ty: var_ty,
                            mutable: false,
                            is_inout_param: false,
                            ownership: OwnershipState::Initialized,
                            buf_state: None,
                            unhandled_err: None,
                        },
                    );
                }

                let mut body_ctx = FnContext {
                    func: ctx.func,
                    vars: body_vars,
                    env: body_env,
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth + 1,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                self.check_stmts(body, &mut body_ctx);
                ctx.temp_counter = body_ctx.temp_counter;

                // Report any unhandled fallible bindings declared inside the loop body.
                let loop_unhandled: Vec<(String, Span)> = body_ctx
                    .vars
                    .iter()
                    .filter(|(k, _)| *k != var && !pre_loop_vars.contains_key(*k))
                    .filter_map(|(k, info)| info.unhandled_err.clone().map(|sp| (k.clone(), sp)))
                    .collect();
                for (name, err_span) in loop_unhandled {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2002UnhandledError,
                            err_span,
                            format!("unhandled fallible binding `{name}` dropped at end of loop iteration"),
                            "Values of fallible type `T ! E` must be propagated with `try` or handled with `catch`.",
                        )
                        .with_suggestion(format!("use `try {name}` or `catch {name} {{ err => ... }}`")),
                    );
                }

                // Detect cross-iteration moves of outer variables (skipping shadowed loop var).
                for (k, pre_info) in &pre_loop_vars {
                    if k == var {
                        continue;
                    }
                    if let Some(post_info) = body_ctx.vars.get(k) {
                        if matches!(pre_info.ownership, OwnershipState::Initialized)
                            && let OwnershipState::Moved { moved_at } = &post_info.ownership
                        {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1002UseAfterMove,
                                    moved_at.clone(),
                                    format!(
                                        "use of moved value `{k}` across `for` loop iterations"
                                    ),
                                    format!(
                                        "`{k}` is declared outside the `for` loop and moved via `sink` without being re-initialized before the next iteration."
                                    ),
                                )
                                .with_related(span.clone(), "loop starts here")
                                .with_suggestion(format!(
                                    "pass `{k}` by `let`/`inout`, re-initialize `{k}` in each iteration, or declare it inside the loop"
                                )),
                            );
                        }

                        if let Some(dst) = ctx.vars.get_mut(k) {
                            if let OwnershipState::Moved { moved_at } = &post_info.ownership {
                                dst.ownership = OwnershipState::Moved {
                                    moved_at: moved_at.clone(),
                                };
                            }
                            dst.buf_state = match (&pre_info.buf_state, &post_info.buf_state) {
                                (Some(a), Some(b)) => Some(a.join(b)),
                                _ => pre_info.buf_state.clone(),
                            };
                            dst.unhandled_err = pre_info
                                .unhandled_err
                                .clone()
                                .or_else(|| post_info.unhandled_err.clone());
                        }
                    }
                }

                // Widen outer mutated variables after the loop.
                for var_name in &mutated {
                    if var_name != var
                        && let Some(info) = ctx.vars.get(var_name)
                        && info.ty.is_int()
                    {
                        ctx.env
                            .set_interval(var_name.clone(), default_interval_for_type(&info.ty));
                    }
                }
            }

            Stmt::Yield {
                is_inout,
                value,
                span,
            } => {
                let Some((yield_mode, expected_ty)) = self.active_subscript.clone() else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1009InvalidYield,
                            span.clone(),
                            "`yield` is only valid inside a `subscript` projection",
                            "Non-escaping borrowed projections can only be yielded from a `subscript` declaration.",
                        )
                        .with_suggestion("use `return` inside regular `fn` or declare a `subscript`"),
                    );
                    let _ = self.check_expr(value, ctx);
                    return;
                };
                self.subscript_saw_yield = true;
                let expects_inout = yield_mode == ParamMode::Inout;
                if *is_inout != expects_inout {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1009InvalidYield,
                        span.clone(),
                        if expects_inout {
                            "`-> inout` subscript must project with `yield inout <place>`"
                        } else {
                            "immutable subscript cannot use `yield inout`"
                        },
                        "Projection mode of `yield` must match the `subscript` signature.",
                    ));
                }
                if *is_inout {
                    if let Some(root_place) = extract_root_place(value) {
                        if let Some(info) = ctx.vars.get(&root_place.root)
                            && !info.mutable
                        {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1008ImmutableMutation,
                                    span.clone(),
                                    format!(
                                        "cannot `yield inout` from immutable binding `{}`",
                                        root_place.display_path()
                                    ),
                                    "Mutable projections require a `var` binding or `inout` parameter.",
                                )
                                .with_suggestion(format!(
                                    "pass `{}` as `inout` to the subscript",
                                    root_place.root
                                )),
                            );
                        }
                    } else {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            "`yield inout` requires a mutable place expression",
                            "Temporary rvalues cannot be projected mutably via `yield inout`.",
                        ));
                    }
                }
                let val_res = self.check_expr(value, ctx);
                if !expr_compatible_with_type(&expected_ty, &val_res) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!(
                            "subscript yield type mismatch: expected `{expected_ty}`, found `{}`",
                            val_res.ty
                        ),
                        "Yielded expression type must match the `subscript` projection type.",
                    ));
                }
            }

            Stmt::Break { span } => {
                if ctx.loop_depth == 0 {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1010InvalidLoopControl,
                            span.clone(),
                            "`break` outside of a loop",
                            "`break` may only appear inside a `while` or `for` loop body.",
                        )
                        .with_suggestion(
                            "move `break` inside a loop or use `return` to exit the function",
                        ),
                    );
                }
            }

            Stmt::Continue { span } => {
                if ctx.loop_depth == 0 {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1010InvalidLoopControl,
                            span.clone(),
                            "`continue` outside of a loop",
                            "`continue` may only appear inside a `while` or `for` loop body.",
                        )
                        .with_suggestion("move `continue` inside a `while` or `for` loop body"),
                    );
                }
            }

            Stmt::RawBlock { caps, body, span } => {
                if caps.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2006UnscopedRaw,
                            span.clone(),
                            "unscoped `raw { ... }` block is forbidden",
                            "Fermix forbids monolithic `raw` blocks; declare fine-grained raw capabilities such as `raw(Mem)`, `raw(Asm)`, or `raw(FFI)`.",
                        )
                        .with_suggestion(
                            "specify explicit raw capabilities, e.g. `raw(Mem) { ... }`",
                        ),
                    );
                } else {
                    for raw_cap in caps {
                        if let Some(canonical) = parse_raw_capability_name(raw_cap) {
                            let allowed = match canonical {
                                Capability::Ffi => {
                                    ctx.func.name == "main"
                                        || has_ffi_capability(&ctx.func.using)
                                        || self.is_trusted_std_context(ctx.func)
                                }
                                Capability::Mem => has_mem_capability(&ctx.func.using),
                                Capability::Asm => has_asm_capability(&ctx.func.using),
                                _ => false,
                            };
                            if !allowed {
                                let cap_name = canonical.as_str();
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::E2007MissingRawCapability,
                                        span.clone(),
                                        format!(
                                            "`raw({cap_name})` requires explicit `using({cap_name})` capability in `{}`",
                                            ctx.func.name
                                        ),
                                        format!(
                                            "Raw capability `{cap_name}` is never granted implicitly; the enclosing function must declare `using({cap_name})`."
                                        ),
                                    )
                                    .with_suggestion(format!(
                                        "add `using({cap_name})` to the signature of `{}`",
                                        ctx.func.name
                                    )),
                                );
                            }
                        } else {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E2006UnscopedRaw,
                                    span.clone(),
                                    format!(
                                        "unknown raw capability `{raw_cap}` in `raw(...)`"
                                    ),
                                    "Supported fine-grained raw capabilities are `Mem`, `Asm`, and `FFI`.",
                                )
                                .with_suggestion(
                                    "replace with a supported raw capability: `Mem`, `Asm`, or `FFI`",
                                ),
                            );
                        }
                    }
                }
                let grants_mem = caps
                    .iter()
                    .any(|c| parse_raw_capability_name(c) == Some(Capability::Mem));
                if grants_mem {
                    ctx.raw_mem_depth += 1;
                }
                for s in body {
                    self.check_stmt(s, ctx);
                }
                if grants_mem {
                    ctx.raw_mem_depth = ctx.raw_mem_depth.saturating_sub(1);
                }
            }

            Stmt::Parallel { branches, span } => {
                self.check_parallel_branches(branches, span, ctx);
            }

            Stmt::WhereCheck { clause } => {
                let (verdict, detail) = ctx.env.eval_predicate(&clause.predicate);
                let pred_str = clause.predicate.to_string();
                self.contracts.push(ContractRecord {
                    context: format!("where check in `{}`", ctx.func.name),
                    predicate: pred_str.clone(),
                    span: clause.span.clone(),
                    verdict,
                    detail: detail.clone(),
                });
                if verdict == ContractVerdict::StaticallyViolated {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3004ContractViolated,
                            clause.span.clone(),
                            format!("`where` contract `{pred_str}` is statically violated"),
                            format!("Static interval/constant analysis proved the predicate always fails ({detail})."),
                        )
                        .with_suggestion("ensure the values satisfy the `where` bound before this check"),
                    );
                } else {
                    // After a passing or runtime-trapped check, the predicate is known to hold.
                    ctx.env.assume_predicate(&clause.predicate);
                }
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr, ctx: &mut FnContext<'a>) -> ExprResult {
        match expr {
            Expr::Lit { lit, .. } => match lit {
                Literal::Unit => ExprResult::new(Type::Unit),
                Literal::Bool(_) => ExprResult::new(Type::Bool),
                Literal::I32(v) => {
                    ExprResult::with_interval(Type::I32, Interval::constant(*v as i128))
                }
                Literal::I64(v) => {
                    ExprResult::with_interval(Type::I64, Interval::constant(*v as i128))
                }
                Literal::Usize(v) => {
                    ExprResult::with_interval(Type::Usize, Interval::constant(*v as i128))
                }
                Literal::F32(_) => ExprResult::new(Type::F32),
                Literal::F64(_) => ExprResult::new(Type::F64),
                Literal::Str(_) => ExprResult::new(Type::Str),
            },

            Expr::Place(place) => self.check_place_read(place, ctx),

            Expr::Sink { place, span } => self.check_place_sink(place, span, ctx),

            Expr::BorrowInout { place, span } => {
                let ty = self.check_place_inout(place, span, ctx);
                ExprResult::new(Type::BorrowedRef {
                    mutable: true,
                    inner: Box::new(ty),
                })
            }

            Expr::StructInit {
                struct_name,
                fields,
                span,
            } => {
                let Some(sdef) = self.structs.get(struct_name).copied() else {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1005UndefinedSymbol,
                        span.clone(),
                        format!("undefined struct `{struct_name}`"),
                        "Cannot construct an undeclared struct.",
                    ));
                    return ExprResult::new(Type::Never);
                };

                for (fname, fexpr) in fields {
                    if matches!(fexpr, Expr::BorrowInout { .. }) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1004InoutEscape,
                                fexpr.span().clone(),
                                format!(
                                    "cannot store `inout` borrow in struct `{struct_name}` field `{fname}`"
                                ),
                                "`inout` references cannot escape into struct fields.",
                            )
                            .with_suggestion("pass an owned value instead of an `inout` borrow"),
                        );
                    }
                    let val_res = self.check_expr(fexpr, ctx);
                    self.consume_if_move_only(fexpr, &val_res.ty, fexpr.span(), ctx);
                    if let Some(fdef) = sdef.fields.iter().find(|f| &f.name == fname) {
                        if !expr_compatible_with_type(&fdef.ty, &val_res) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                fexpr.span().clone(),
                                format!(
                                    "field `{fname}` of `{struct_name}` expects `{}`, found `{}`",
                                    fdef.ty, val_res.ty
                                ),
                                "Struct field initializer does not match field type.",
                            ));
                        } else if let Some(bf_spec) = self.bitfield_structs.get(struct_name)
                            && let Some(bf_field) =
                                bf_spec.fields.iter().find(|bf| &bf.field_name == fname)
                            && bf_field.width > 0
                            && bf_field.width <= 64
                            && let (Some(lo), Some(hi)) =
                                (val_res.interval.min, val_res.interval.max)
                            && lo == hi
                        {
                            let max_val: i128 = if bf_field.width == 64 {
                                u64::MAX as i128
                            } else {
                                (1i128 << bf_field.width) - 1
                            };
                            if lo < 0 || lo > max_val {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E3003InvalidBufOp,
                                    fexpr.span().clone(),
                                    format!(
                                        "constant `{lo}` exceeds {}-bit field `{struct_name}.{fname}` (max {max_val})",
                                        bf_field.width
                                    ),
                                    "Bitfield initializer constants must fit within `[0, 2^width - 1]`.",
                                ));
                            }
                        }
                    } else {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            fexpr.span().clone(),
                            format!("struct `{struct_name}` has no field `{fname}`"),
                            "Unknown field in struct initializer.",
                        ));
                    }
                }
                ExprResult::new(Type::Struct(struct_name.clone()))
            }

            Expr::Call { callee, args, span } => self.check_call(callee, args, span, ctx),

            Expr::Binary { op, lhs, rhs, span } => {
                let lr = self.check_expr(lhs, ctx);
                let rr = self.check_expr(rhs, ctx);
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                        let is_numeric = lr.ty.is_int() || lr.ty.is_float();
                        if !is_numeric || !types_compatible(&lr.ty, &rr.ty) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    span.clone(),
                                    format!(
                                        "arithmetic operator requires matching numeric operands, found `{}` and `{}`",
                                        lr.ty, rr.ty
                                    ),
                                    "Both operands must share the same integer or floating-point type.",
                                ),
                            );
                            return ExprResult::new(lr.ty);
                        }
                        if lr.ty.is_float() {
                            return ExprResult::new(lr.ty);
                        }
                        let interval = match op {
                            BinOp::Add => lr.interval.add(rr.interval),
                            BinOp::Sub => lr.interval.sub(rr.interval),
                            BinOp::Mul => lr.interval.mul(rr.interval),
                            BinOp::Div => Interval::top(),
                            _ => unreachable!(),
                        };
                        ExprResult::with_interval(lr.ty, interval)
                    }
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                        if !lr.ty.is_int() || !types_compatible(&lr.ty, &rr.ty) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    span.clone(),
                                    format!(
                                        "bitwise operator requires matching integer operands, found `{}` and `{}`",
                                        lr.ty, rr.ty
                                    ),
                                    "Bitwise `&`, `|`, and `^` require matching integer operands.",
                                ),
                            );
                            return ExprResult::new(lr.ty);
                        }
                        let interval = match op {
                            BinOp::BitAnd => lr.interval.bit_and(rr.interval),
                            BinOp::BitOr => lr.interval.bit_or(rr.interval),
                            BinOp::BitXor => lr.interval.bit_xor(rr.interval),
                            _ => unreachable!(),
                        };
                        ExprResult::with_interval(lr.ty, interval)
                    }
                    BinOp::Shl | BinOp::Shr => {
                        if !lr.ty.is_int() || !rr.ty.is_int() {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "shift operator requires integer operands, found `{}` and `{}`",
                                    lr.ty, rr.ty
                                ),
                                "Shift `<<` and `>>` require integer operands.",
                            ));
                            return ExprResult::new(lr.ty);
                        }
                        let interval = match op {
                            BinOp::Shr => {
                                let max_shift = match lr.ty {
                                    Type::I8 | Type::U8 => 8,
                                    Type::I16 | Type::U16 => 16,
                                    Type::I32 | Type::U32 => 32,
                                    Type::I64 | Type::U64 | Type::Isize => 63,
                                    Type::Usize => 32,
                                    _ => 0,
                                };
                                lr.interval.shr_bounded(rr.interval, max_shift)
                            }
                            BinOp::Shl => Interval::top(),
                            _ => unreachable!(),
                        };
                        ExprResult::with_interval(lr.ty, interval)
                    }
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        if !types_compatible(&lr.ty, &rr.ty) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    span.clone(),
                                    format!(
                                        "comparison requires matching operand types, found `{}` and `{}`",
                                        lr.ty, rr.ty
                                    ),
                                    "Operands of a comparison must have compatible types.",
                                ),
                            );
                        }
                        ExprResult::new(Type::Bool)
                    }
                    BinOp::And | BinOp::Or => {
                        if !types_compatible(&Type::Bool, &lr.ty)
                            || !types_compatible(&Type::Bool, &rr.ty)
                        {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    span.clone(),
                                    format!(
                                        "logical operator requires `bool` operands, found `{}` and `{}`",
                                        lr.ty, rr.ty
                                    ),
                                    "Logical `&&` and `||` require boolean operands.",
                                ),
                            );
                        }
                        ExprResult::new(Type::Bool)
                    }
                }
            }

            Expr::Unary { op, operand, span } => {
                let r = self.check_expr(operand, ctx);
                match op {
                    UnOp::Neg => {
                        if !r.ty.is_int() && !r.ty.is_float() {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!("unary `-` requires numeric operand, found `{}`", r.ty),
                                "Negation is only defined on numeric types.",
                            ));
                        }
                        if r.ty.is_float() {
                            ExprResult::new(r.ty)
                        } else {
                            ExprResult::with_interval(r.ty, r.interval.neg())
                        }
                    }
                    UnOp::Not => {
                        if !types_compatible(&Type::Bool, &r.ty) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!("unary `!` requires `bool` operand, found `{}`", r.ty),
                                "Logical negation requires a boolean operand.",
                            ));
                        }
                        ExprResult::new(Type::Bool)
                    }
                }
            }

            Expr::Try { expr: inner, span } => {
                if let Expr::Place(p) = inner.as_ref()
                    && p.fields.is_empty()
                    && let Some(info) = ctx.vars.get_mut(&p.root)
                {
                    info.unhandled_err = None;
                }
                let inner_res = self.check_expr(inner, ctx);
                match inner_res.ty {
                    Type::Fallible { ok, err } => match &ctx.func.ret_ty {
                        Type::Fallible { err: fn_err, .. } if types_compatible(fn_err, &err) => {
                            ExprResult::new(*ok)
                        }
                        Type::Fallible { err: fn_err, .. } => {
                            self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::E2003InvalidErrorPropagation,
                                        span.clone(),
                                        format!(
                                            "cannot propagate error `{err}` in function `{}` returning error `{fn_err}`",
                                            ctx.func.name
                                        ),
                                        "Propagated error type must match the enclosing function's `! Err` type.",
                                    )
                                    .with_suggestion(format!(
                                        "handle `{err}` locally with `catch` or align the return error type"
                                    )),
                                );
                            ExprResult::new(*ok)
                        }
                        _ => {
                            self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::E2003InvalidErrorPropagation,
                                        span.clone(),
                                        format!(
                                            "cannot use `try` in non-fallible function `{}`",
                                            ctx.func.name
                                        ),
                                        format!(
                                            "Function `{}` returns `{}`, which cannot propagate error `{err}`.",
                                            ctx.func.name, ctx.func.ret_ty
                                        ),
                                    )
                                    .with_suggestion(format!(
                                        "change return type to `{} ! {err}` or handle locally with `catch`",
                                        ctx.func.ret_ty
                                    )),
                                );
                            ExprResult::new(*ok)
                        }
                    },
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "`try` requires a fallible `T ! E` expression, found `{other}`"
                            ),
                            "Error propagation can only be applied to fallible values.",
                        ));
                        ExprResult::new(other)
                    }
                }
            }

            Expr::Catch {
                expr: inner,
                err_binding,
                fallback,
                span,
            } => {
                if let Expr::Place(p) = inner.as_ref()
                    && p.fields.is_empty()
                    && let Some(info) = ctx.vars.get_mut(&p.root)
                {
                    info.unhandled_err = None;
                }
                let inner_res = self.check_expr(inner, ctx);
                match inner_res.ty {
                    Type::Fallible { ok, err } => {
                        self.record_local_type(&ctx.func.name, err_binding, &err);
                        let mut fb_ctx = FnContext {
                            func: ctx.func,
                            vars: ctx.vars.clone(),
                            env: ctx.env.clone(),
                            temp_counter: ctx.temp_counter,
                            loop_depth: ctx.loop_depth,
                            raw_mem_depth: ctx.raw_mem_depth,
                        };
                        fb_ctx.vars.insert(
                            err_binding.clone(),
                            VarInfo {
                                ty: *err,
                                mutable: false,
                                is_inout_param: false,
                                ownership: OwnershipState::Initialized,
                                buf_state: None,
                                unhandled_err: None,
                            },
                        );
                        let fb_res = self.check_expr(fallback, &mut fb_ctx);
                        ctx.temp_counter = fb_ctx.temp_counter;

                        if fb_res.ty != Type::Never {
                            ctx.env = ctx.env.join(&fb_ctx.env);
                            let existing_keys: Vec<String> = ctx.vars.keys().cloned().collect();
                            for k in existing_keys {
                                if k == *err_binding {
                                    continue;
                                }
                                if let (Some(cur), Some(fb)) =
                                    (ctx.vars.get(&k), fb_ctx.vars.get(&k))
                                {
                                    let merged_ownership = match (&cur.ownership, &fb.ownership) {
                                        (OwnershipState::Moved { moved_at }, _) => {
                                            OwnershipState::Moved {
                                                moved_at: moved_at.clone(),
                                            }
                                        }
                                        (_, OwnershipState::Moved { moved_at }) => {
                                            OwnershipState::Moved {
                                                moved_at: moved_at.clone(),
                                            }
                                        }
                                        (
                                            OwnershipState::Initialized,
                                            OwnershipState::Initialized,
                                        ) => OwnershipState::Initialized,
                                    };
                                    let merged_buf = match (&cur.buf_state, &fb.buf_state) {
                                        (Some(a), Some(b)) => Some(a.join(b)),
                                        _ => cur.buf_state.clone(),
                                    };
                                    let merged_unhandled = cur
                                        .unhandled_err
                                        .clone()
                                        .or_else(|| fb.unhandled_err.clone());
                                    if let Some(dst) = ctx.vars.get_mut(&k) {
                                        dst.ownership = merged_ownership;
                                        dst.buf_state = merged_buf;
                                        dst.unhandled_err = merged_unhandled;
                                    }
                                }
                            }
                        }

                        if !types_compatible(&ok, &fb_res.ty) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "`catch` fallback type mismatch: expected `{ok}`, found `{}`",
                                    fb_res.ty
                                ),
                                "Fallback branch of `catch` must match the success type `T`.",
                            ));
                        }
                        if ok.is_int() {
                            let iv = default_interval_for_type(&ok);
                            ExprResult::with_interval(*ok, iv)
                        } else {
                            ExprResult::new(*ok)
                        }
                    }
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "`catch` requires a fallible `T ! E` expression, found `{other}`"
                            ),
                            "Error handling can only be applied to fallible values.",
                        ));
                        ExprResult::new(other)
                    }
                }
            }

            Expr::OkVal {
                expr: inner,
                err_ty,
                span,
            } => {
                self.validate_type_exists(err_ty, span);
                let inner_res = self.check_expr(inner, ctx);
                self.consume_if_move_only(inner, &inner_res.ty, span, ctx);
                ExprResult::new(Type::Fallible {
                    ok: Box::new(inner_res.ty),
                    err: Box::new(err_ty.clone()),
                })
            }

            Expr::ErrVal {
                ok_ty,
                expr: inner,
                span,
            } => {
                self.validate_type_exists(ok_ty, span);
                let inner_res = self.check_expr(inner, ctx);
                self.consume_if_move_only(inner, &inner_res.ty, span, ctx);
                ExprResult::new(Type::Fallible {
                    ok: Box::new(ok_ty.clone()),
                    err: Box::new(inner_res.ty),
                })
            }

            Expr::UninitBufNew { elem_ty, len, span } => {
                self.validate_type_exists(elem_ty, span);
                ExprResult {
                    ty: Type::UninitBuf {
                        elem: Box::new(elem_ty.clone()),
                        len: *len,
                    },
                    interval: Interval::top(),
                    fresh_uninit_buf: Some(*len),
                    fresh_slice_len: None,
                }
            }

            Expr::BufWrite {
                target,
                index,
                value,
                span,
            } => {
                let idx_res = self.check_expr(index, ctx);
                let val_res = self.check_expr(value, ctx);
                self.consume_if_move_only(value, &val_res.ty, span, ctx);

                if !idx_res.ty.is_int() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        index.span().clone(),
                        format!("buffer index must be an integer, found `{}`", idx_res.ty),
                        "Buffer indexing requires an integer index.",
                    ));
                }

                let Some(info) = ctx.vars.get(&target.root).cloned() else {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1005UndefinedSymbol,
                        target.span.clone(),
                        format!("undefined buffer `{}`", target.root),
                        "Buffer variable is not declared in scope.",
                    ));
                    return ExprResult::new(Type::Unit);
                };

                if !info.mutable {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            format!("cannot write to immutable buffer `{}`", target.root),
                            "Writing into an `UninitBuf` requires a mutable binding (`var` or `inout`).",
                        )
                        .with_suggestion(format!("declare `{}` as `var`", target.root)),
                    );
                }

                if let OwnershipState::Moved { moved_at } = &info.ownership {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1002UseAfterMove,
                            target.span.clone(),
                            format!("cannot write to moved buffer `{}`", target.root),
                            "Buffer was already consumed by `sink`.",
                        )
                        .with_related(
                            moved_at.clone(),
                            format!("`{}` was moved here", target.root),
                        ),
                    );
                    return ExprResult::new(Type::Unit);
                }

                match &info.ty {
                    Type::UninitBuf { elem, len } => {
                        if !types_compatible(elem, &val_res.ty) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                value.span().clone(),
                                format!(
                                    "buffer element type mismatch: expected `{elem}`, found `{}`",
                                    val_res.ty
                                ),
                                "Value written to `UninitBuf` must match its element type.",
                            ));
                        }
                        // Bounds check for statically known length.
                        if let Some(n) = len {
                            if let Some(max_i) = idx_res.interval.max
                                && max_i < 0
                            {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E3003InvalidBufOp,
                                    index.span().clone(),
                                    format!("negative buffer write index on `{}`", target.root),
                                    "Index is statically proven negative.",
                                ));
                            } else if let Some(min_i) = idx_res.interval.min
                                && min_i >= *n as i128
                            {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E3003InvalidBufOp,
                                    index.span().clone(),
                                    format!(
                                        "out-of-bounds write on `{}` of length {n}",
                                        target.root
                                    ),
                                    format!(
                                        "Index interval {} is >= buffer length {n}.",
                                        idx_res.interval
                                    ),
                                ));
                            }
                        }

                        if let Some(c) = idx_res.interval.as_const()
                            && c >= 0
                            && let Some(var_mut) = ctx.vars.get_mut(&target.root)
                            && let Some(ref mut bstate) = var_mut.buf_state
                        {
                            bstate.mark_index_written(c as usize);
                        }
                    }
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E3003InvalidBufOp,
                            span.clone(),
                            format!("`buf_write` requires `UninitBuf`, found `{other}`"),
                            "Buffer write operations only apply to `UninitBuf` values.",
                        ));
                    }
                }
                ExprResult::new(Type::Unit)
            }

            Expr::BufFill {
                target,
                value,
                span,
            } => {
                let val_res = self.check_expr(value, ctx);
                self.consume_if_move_only(value, &val_res.ty, span, ctx);
                let Some(info) = ctx.vars.get(&target.root).cloned() else {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1005UndefinedSymbol,
                        target.span.clone(),
                        format!("undefined buffer `{}`", target.root),
                        "Buffer variable is not declared in scope.",
                    ));
                    return ExprResult::new(Type::Unit);
                };

                if !info.mutable {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            format!("cannot fill immutable buffer `{}`", target.root),
                            "Initializing an `UninitBuf` requires a mutable binding.",
                        )
                        .with_suggestion(format!("declare `{}` as `var`", target.root)),
                    );
                }

                if let OwnershipState::Moved { moved_at } = &info.ownership {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1002UseAfterMove,
                            target.span.clone(),
                            format!("cannot fill moved buffer `{}`", target.root),
                            "Buffer was already consumed by `sink`.",
                        )
                        .with_related(
                            moved_at.clone(),
                            format!("`{}` was moved here", target.root),
                        ),
                    );
                    return ExprResult::new(Type::Unit);
                }

                match &info.ty {
                    Type::UninitBuf { elem, .. } => {
                        if !types_compatible(elem, &val_res.ty) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                value.span().clone(),
                                format!(
                                    "buffer fill type mismatch: expected `{elem}`, found `{}`",
                                    val_res.ty
                                ),
                                "Fill value must match the `UninitBuf` element type.",
                            ));
                        }
                        if let Some(var_mut) = ctx.vars.get_mut(&target.root)
                            && let Some(ref mut bstate) = var_mut.buf_state
                        {
                            bstate.mark_filled();
                        }
                    }
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E3003InvalidBufOp,
                            span.clone(),
                            format!("`buf_fill` requires `UninitBuf`, found `{other}`"),
                            "Buffer fill operations only apply to `UninitBuf` values.",
                        ));
                    }
                }
                ExprResult::new(Type::Unit)
            }

            Expr::BufRead {
                target,
                index,
                span,
            } => {
                let idx_res = self.check_expr(index, ctx);
                let Some(info) = ctx.vars.get(&target.root).cloned() else {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1005UndefinedSymbol,
                        target.span.clone(),
                        format!("undefined buffer `{}`", target.root),
                        "Buffer variable is not declared in scope.",
                    ));
                    return ExprResult::new(Type::Never);
                };

                if let OwnershipState::Moved { moved_at } = &info.ownership {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1002UseAfterMove,
                            target.span.clone(),
                            format!("cannot read from moved buffer `{}`", target.root),
                            "Buffer was already consumed by `sink`.",
                        )
                        .with_related(
                            moved_at.clone(),
                            format!("`{}` was moved here", target.root),
                        ),
                    );
                    return ExprResult::new(Type::Never);
                }

                match &info.ty {
                    Type::UninitBuf { elem, len } => {
                        let const_idx = idx_res
                            .interval
                            .as_const()
                            .and_then(|c| usize::try_from(c).ok());
                        let readable = info
                            .buf_state
                            .as_ref()
                            .is_some_and(|st| st.is_index_readable(const_idx));
                        if !readable {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E3001ReadUninitBuf,
                                    span.clone(),
                                    format!(
                                        "cannot read from uninitialized buffer `{}`",
                                        target.root
                                    ),
                                    "Reading from `UninitBuf` is forbidden until the buffer (or target index) has been written and initialized.",
                                )
                                .with_suggestion(format!(
                                    "initialize `{}` with `buf_fill` or write to the index before reading",
                                    target.root
                                )),
                            );
                        }
                        if let Some(n) = len
                            && let Some(min_i) = idx_res.interval.min
                            && min_i >= *n as i128
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                index.span().clone(),
                                format!("out-of-bounds read on `{}` of length {n}", target.root),
                                format!(
                                    "Index interval {} is >= buffer length {n}.",
                                    idx_res.interval
                                ),
                            ));
                        }
                        ExprResult::new((**elem).clone())
                    }
                    Type::Slice(elem) => ExprResult::new((**elem).clone()),
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E3003InvalidBufOp,
                            span.clone(),
                            format!("`buf_read` requires `UninitBuf` or slice, found `{other}`"),
                            "Buffer read operations only apply to buffers and slices.",
                        ));
                        ExprResult::new(Type::Never)
                    }
                }
            }

            Expr::BufFreeze { target, span } => {
                let Some(info) = ctx.vars.get(&target.root).cloned() else {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1005UndefinedSymbol,
                        target.span.clone(),
                        format!("undefined buffer `{}`", target.root),
                        "Buffer variable is not declared in scope.",
                    ));
                    return ExprResult::new(Type::Never);
                };

                if let OwnershipState::Moved { moved_at } = &info.ownership {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1002UseAfterMove,
                            target.span.clone(),
                            format!("cannot freeze moved buffer `{}`", target.root),
                            "Buffer was already consumed by `sink`.",
                        )
                        .with_related(
                            moved_at.clone(),
                            format!("`{}` was moved here", target.root),
                        ),
                    );
                    return ExprResult::new(Type::Never);
                }

                match &info.ty {
                    Type::UninitBuf { elem, .. } => {
                        let ready = info
                            .buf_state
                            .as_ref()
                            .is_some_and(BufState::is_fully_initialized);
                        if !ready {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E3002FreezeUninitBuf,
                                    span.clone(),
                                    format!(
                                        "cannot freeze uninitialized or partially initialized buffer `{}`",
                                        target.root
                                    ),
                                    "All elements of `UninitBuf` must be initialized before freezing into a readable slice.",
                                )
                                .with_suggestion(format!(
                                    "call `buf_fill` or initialize every element of `{}` before freezing",
                                    target.root
                                )),
                            );
                        }
                        ExprResult::new(Type::Slice(elem.clone()))
                    }
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E3003InvalidBufOp,
                            span.clone(),
                            format!("`buf_freeze` requires `UninitBuf`, found `{other}`"),
                            "Only `UninitBuf` values can be frozen into readable slices.",
                        ));
                        ExprResult::new(Type::Never)
                    }
                }
            }

            Expr::ArrayLit { elems, span } => {
                if elems.is_empty() {
                    return ExprResult {
                        ty: Type::Slice(Box::new(Type::Never)),
                        interval: Interval::top(),
                        fresh_uninit_buf: None,
                        fresh_slice_len: Some(0),
                    };
                }
                let first_res = self.check_expr(&elems[0], ctx);
                self.consume_if_move_only(&elems[0], &first_res.ty, elems[0].span(), ctx);
                let elem_ty = first_res.ty;
                for elem in &elems[1..] {
                    let r = self.check_expr(elem, ctx);
                    self.consume_if_move_only(elem, &r.ty, elem.span(), ctx);
                    if !types_compatible(&elem_ty, &r.ty) {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            elem.span().clone(),
                            format!(
                                "array literal element type mismatch: expected `{elem_ty}`, found `{}`",
                                r.ty
                            ),
                            "All elements of an array/slice literal must share a compatible type.",
                        ));
                    }
                }
                let _ = span;
                ExprResult {
                    ty: Type::Slice(Box::new(elem_ty)),
                    interval: Interval::top(),
                    fresh_uninit_buf: None,
                    fresh_slice_len: Some(elems.len()),
                }
            }

            Expr::Index {
                target,
                index,
                span,
            } => {
                let target_res = self.check_expr(target, ctx);
                let idx_res = self.check_expr(index, ctx);

                if !idx_res.ty.is_int() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        index.span().clone(),
                        format!("index must be an integer, found `{}`", idx_res.ty),
                        "Array and slice indexing requires an integer index.",
                    ));
                }

                if let Some(max_i) = idx_res.interval.max
                    && max_i < 0
                {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E3003InvalidBufOp,
                        index.span().clone(),
                        "negative index in slice/buffer indexing",
                        "Index is statically proven negative.",
                    ));
                }

                match target_res.ty {
                    Type::Slice(elem) => {
                        if let Expr::Place(p) = target.as_ref()
                            && p.fields.is_empty()
                            && let Some(len_const) =
                                ctx.env.get_interval(&format!("{}.len", p.root)).as_const()
                            && let Some(min_i) = idx_res.interval.min
                            && min_i >= len_const
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                index.span().clone(),
                                format!(
                                    "out-of-bounds index on `{}` of length {len_const}",
                                    p.root
                                ),
                                format!(
                                    "Index interval {} is >= slice length {len_const}.",
                                    idx_res.interval
                                ),
                            ));
                        }
                        ExprResult::new(*elem)
                    }
                    Type::Array { elem, len } => {
                        if let Some(min_i) = idx_res.interval.min
                            && min_i >= len as i128
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                index.span().clone(),
                                format!("out-of-bounds index on array of length {len}"),
                                format!(
                                    "Index interval {} is >= array length {len}.",
                                    idx_res.interval
                                ),
                            ));
                        }
                        ExprResult::new(*elem)
                    }
                    Type::UninitBuf { elem, len } => {
                        if let Expr::Place(p) = target.as_ref()
                            && p.fields.is_empty()
                            && let Some(info) = ctx.vars.get(&p.root)
                        {
                            let const_idx = idx_res
                                .interval
                                .as_const()
                                .and_then(|c| usize::try_from(c).ok());
                            let readable = info
                                .buf_state
                                .as_ref()
                                .is_some_and(|st| st.is_index_readable(const_idx));
                            if !readable {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::E3001ReadUninitBuf,
                                        span.clone(),
                                        format!(
                                            "cannot index into uninitialized buffer `{}`",
                                            p.root
                                        ),
                                        "Reading from `UninitBuf` is forbidden until the buffer (or target index) has been initialized.",
                                    )
                                    .with_suggestion(format!(
                                        "initialize `{}` before indexing",
                                        p.root
                                    )),
                                );
                            }
                        }
                        if let Some(n) = len
                            && let Some(min_i) = idx_res.interval.min
                            && min_i >= n as i128
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                index.span().clone(),
                                format!("out-of-bounds index on buffer of length {n}"),
                                format!(
                                    "Index interval {} is >= buffer length {n}.",
                                    idx_res.interval
                                ),
                            ));
                        }
                        ExprResult::new(*elem)
                    }
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!("cannot index into non-indexable type `{other}`"),
                            "Indexing is only supported on arrays, slices, and buffers.",
                        ));
                        ExprResult::new(Type::Never)
                    }
                }
            }

            Expr::SliceLen { target, span } => {
                let target_res = self.check_expr(target, ctx);
                match target_res.ty {
                    Type::Array { len, .. } => {
                        ExprResult::with_interval(Type::Usize, Interval::constant(len as i128))
                    }
                    Type::Slice(_) | Type::UninitBuf { .. } | Type::Str => {
                        let interval = if let Expr::Place(p) = target.as_ref()
                            && p.fields.is_empty()
                        {
                            ctx.env
                                .intervals
                                .get(&format!("{}.len", p.root))
                                .copied()
                                .unwrap_or(Interval::non_negative())
                        } else if let Some(n) = target_res.fresh_slice_len {
                            Interval::constant(n as i128)
                        } else {
                            Interval::non_negative()
                        };
                        ExprResult::with_interval(Type::Usize, interval)
                    }
                    other => {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!("cannot query `.len` on type `{other}`"),
                            "`.len` is only supported on arrays, slices, `UninitBuf`, and `str`.",
                        ));
                        ExprResult::new(Type::Usize)
                    }
                }
            }

            Expr::EnumConstruct {
                enum_name,
                variant,
                payload,
                span,
            } => {
                let Some(&edef) = self.enums.get(enum_name) else {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            span.clone(),
                            format!("undefined enum `{enum_name}`"),
                            "Cannot construct a variant of an undeclared enum.",
                        )
                        .with_suggestion(format!("declare `enum {enum_name} {{ ... }}` first")),
                    );
                    for p in payload {
                        let _ = self.check_expr(p, ctx);
                    }
                    return ExprResult::new(Type::Enum(enum_name.clone()));
                };

                let Some(vdef) = edef.variants.iter().find(|v| &v.name == variant) else {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1005UndefinedSymbol,
                        span.clone(),
                        format!("enum `{enum_name}` has no variant `{variant}`"),
                        "Variant name is not declared in this enum.",
                    ));
                    for p in payload {
                        let _ = self.check_expr(p, ctx);
                    }
                    return ExprResult::new(Type::Enum(enum_name.clone()));
                };

                if payload.len() != vdef.payload.len() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1007CallSignatureMismatch,
                        span.clone(),
                        format!(
                            "variant `{enum_name}.{variant}` expects {} payload value(s), found {}",
                            vdef.payload.len(),
                            payload.len()
                        ),
                        "Enum variant construction arity must match the variant declaration.",
                    ));
                }

                for (idx, pexpr) in payload.iter().enumerate() {
                    let pres = self.check_expr(pexpr, ctx);
                    self.consume_if_move_only(pexpr, &pres.ty, pexpr.span(), ctx);
                    if let Some(expected_ty) = vdef.payload.get(idx)
                        && !expr_compatible_with_type(expected_ty, &pres)
                    {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                pexpr.span().clone(),
                                format!(
                                    "payload #{idx} of `{enum_name}.{variant}` expected `{expected_ty}`, found `{}`",
                                    pres.ty
                                ),
                                "Enum variant payload type must match the variant declaration.",
                            ),
                        );
                    }
                }

                ExprResult::new(Type::Enum(enum_name.clone()))
            }

            Expr::Match {
                scrutinee,
                arms,
                span,
            } => {
                let scrut_res = self.check_expr(scrutinee, ctx);
                let enum_def: Option<&'a EnumDef> = match &scrut_res.ty {
                    Type::Enum(ename) => self.enums.get(ename).copied(),
                    Type::Struct(sname) => self.enums.get(sname).copied(),
                    _ => None,
                };

                let mut covered_variants: BTreeSet<String> = BTreeSet::new();
                let mut covered_bools: BTreeSet<bool> = BTreeSet::new();
                let mut has_wildcard = false;
                let mut unified_ty: Option<Type> = None;

                for arm in arms {
                    let mut arm_ctx = FnContext {
                        func: ctx.func,
                        vars: ctx.vars.clone(),
                        env: ctx.env.clone(),
                        temp_counter: ctx.temp_counter,
                        loop_depth: ctx.loop_depth,
                        raw_mem_depth: ctx.raw_mem_depth,
                    };

                    match &arm.pattern {
                        MatchPattern::Wildcard => {
                            has_wildcard = true;
                        }
                        MatchPattern::Variant {
                            enum_name,
                            variant,
                            bindings,
                        } => {
                            if let Some(edef) = enum_def {
                                if let Some(en) = enum_name
                                    && en != &edef.name
                                {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1006TypeMismatch,
                                        arm.span.clone(),
                                        format!(
                                            "match arm pattern `{en}.{variant}` does not match scrutinee enum `{}`",
                                            edef.name
                                        ),
                                        "Match arm enum qualifier must match the scrutinee type.",
                                    ));
                                }
                                if let Some(vdef) =
                                    edef.variants.iter().find(|v| &v.name == variant)
                                {
                                    covered_variants.insert(variant.clone());
                                    if bindings.len() != vdef.payload.len() {
                                        self.diagnostics.push(Diagnostic::error(
                                            DiagnosticCode::E1007CallSignatureMismatch,
                                            arm.span.clone(),
                                            format!(
                                                "pattern `{}.{variant}` binds {} field(s), but variant has {} payload field(s)",
                                                edef.name,
                                                bindings.len(),
                                                vdef.payload.len()
                                            ),
                                            "Variant pattern binding count must match the variant payload arity.",
                                        ));
                                    }
                                    for (bname, pty) in bindings.iter().zip(vdef.payload.iter()) {
                                        if bname != "_" {
                                            if pty.is_int() {
                                                arm_ctx.env.set_interval(
                                                    bname.clone(),
                                                    default_interval_for_type(pty),
                                                );
                                            }
                                            arm_ctx.vars.insert(
                                                bname.clone(),
                                                VarInfo {
                                                    ty: pty.clone(),
                                                    mutable: false,
                                                    is_inout_param: false,
                                                    ownership: OwnershipState::Initialized,
                                                    buf_state: None,
                                                    unhandled_err: None,
                                                },
                                            );
                                        }
                                    }
                                } else {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1005UndefinedSymbol,
                                        arm.span.clone(),
                                        format!("enum `{}` has no variant `{variant}`", edef.name),
                                        "Match arm references an undeclared enum variant.",
                                    ));
                                }
                            } else {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    arm.span.clone(),
                                    format!(
                                        "variant pattern `{variant}` cannot match non-enum scrutinee of type `{}`",
                                        scrut_res.ty
                                    ),
                                    "Variant patterns are only valid when matching on an enum.",
                                ));
                            }
                        }
                        MatchPattern::Literal(lit) => {
                            if let Literal::Bool(b) = lit {
                                covered_bools.insert(*b);
                            }
                        }
                    }

                    let arm_res = self.check_expr(&arm.body, &mut arm_ctx);
                    ctx.temp_counter = arm_ctx.temp_counter;

                    if arm_res.ty != Type::Never {
                        match &unified_ty {
                            None => unified_ty = Some(arm_res.ty),
                            Some(expected) if !expr_compatible_with_type(expected, &arm_res) => {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    arm.body.span().clone(),
                                    format!(
                                        "match arm type mismatch: expected `{expected}`, found `{}`",
                                        arm_res.ty
                                    ),
                                    "All arms of a `match` expression must evaluate to compatible types.",
                                ));
                            }
                            _ => {}
                        }
                    }
                }

                // Exhaustiveness check.
                if let Some(edef) = enum_def {
                    if !has_wildcard {
                        let missing: Vec<&str> = edef
                            .variants
                            .iter()
                            .filter(|v| !covered_variants.contains(&v.name))
                            .map(|v| v.name.as_str())
                            .collect();
                        if !missing.is_empty() {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E3005NonExhaustiveMatch,
                                    span.clone(),
                                    format!(
                                        "non-exhaustive `match` on enum `{}`: missing variant(s): {}",
                                        edef.name,
                                        missing.join(", ")
                                    ),
                                    "Every variant of an enum must be handled explicitly or covered by a wildcard `_` arm.",
                                )
                                .with_suggestion(format!(
                                    "add match arm(s) for {} or add a `_ => ...` wildcard arm",
                                    missing
                                        .iter()
                                        .map(|m| format!("{}.{m}", edef.name))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )),
                            );
                        }
                    }
                } else if scrut_res.ty == Type::Bool
                    && !has_wildcard
                    && !(covered_bools.contains(&true) && covered_bools.contains(&false))
                {
                    let missing =
                        if !covered_bools.contains(&true) && !covered_bools.contains(&false) {
                            "true, false"
                        } else if !covered_bools.contains(&true) {
                            "true"
                        } else {
                            "false"
                        };
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3005NonExhaustiveMatch,
                            span.clone(),
                            format!("non-exhaustive `match` on `bool`: missing {missing}"),
                            "Matching on `bool` must cover both `true` and `false` or include a wildcard `_` arm.",
                        )
                        .with_suggestion("add the missing boolean arm or a `_ => ...` wildcard arm"),
                    );
                } else if scrut_res.ty.is_int() && !has_wildcard {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3005NonExhaustiveMatch,
                            span.clone(),
                            format!(
                                "non-exhaustive `match` on integer type `{}`: missing wildcard `_` arm",
                                scrut_res.ty
                            ),
                            "Matching on an integer type must include a wildcard `_` arm.",
                        )
                        .with_suggestion("add a `_ => ...` wildcard arm"),
                    );
                }

                let res_ty = unified_ty.unwrap_or(if arms.is_empty() {
                    Type::Unit
                } else {
                    Type::Never
                });
                ExprResult::new(res_ty)
            }

            Expr::Block { stmts, tail, .. } => {
                let existing_keys: BTreeSet<String> = ctx.vars.keys().cloned().collect();
                let mut block_ctx = FnContext {
                    func: ctx.func,
                    vars: ctx.vars.clone(),
                    env: ctx.env.clone(),
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                self.check_stmts(stmts, &mut block_ctx);
                let terminates = block_always_terminates(stmts);
                let res = if let Some(tail_expr) = tail {
                    let tail_res = self.check_expr(tail_expr, &mut block_ctx);
                    if terminates {
                        ExprResult::new(Type::Never)
                    } else {
                        tail_res
                    }
                } else if terminates {
                    ExprResult::new(Type::Never)
                } else {
                    ExprResult::new(Type::Unit)
                };
                ctx.temp_counter = block_ctx.temp_counter;

                let unhandled_local: Vec<(String, Span)> = block_ctx
                    .vars
                    .iter()
                    .filter(|(k, _)| !existing_keys.contains(*k))
                    .filter_map(|(name, info)| {
                        info.unhandled_err.clone().map(|sp| (name.clone(), sp))
                    })
                    .collect();
                for (name, sp) in unhandled_local {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2002UnhandledError,
                            sp,
                            format!("unhandled fallible binding `{name}`"),
                            "Fermix requires every `! Err` binding to be propagated with `try` or handled with `catch` before scope exit.",
                        )
                        .with_suggestion(format!(
                            "handle `{name}` with `catch` or propagate it with `try`"
                        )),
                    );
                }

                if res.ty != Type::Never {
                    for k in &existing_keys {
                        if let Some(updated) = block_ctx.vars.get(k) {
                            ctx.vars.insert(k.clone(), updated.clone());
                        }
                    }
                    ctx.env = block_ctx.env;
                }
                res
            }

            Expr::If {
                cond,
                then_branch,
                else_branch,
                span,
            } => {
                let cond_res = self.check_expr(cond, ctx);
                if !types_compatible(&Type::Bool, &cond_res.ty) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        cond.span().clone(),
                        format!("`if` condition must be `bool`, found `{}`", cond_res.ty),
                        "Conditional expressions require a boolean condition.",
                    ));
                }
                let pred = expr_to_predicate(cond);
                let mut then_ctx = FnContext {
                    func: ctx.func,
                    vars: ctx.vars.clone(),
                    env: ctx.env.clone(),
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth,
                    raw_mem_depth: ctx.raw_mem_depth,
                };
                if let Some(ref p) = pred {
                    assume_predicate_refined(&mut then_ctx.env, p);
                }
                let then_res = self.check_expr(then_branch, &mut then_ctx);

                if let Some(else_expr) = else_branch {
                    let mut else_ctx = FnContext {
                        func: ctx.func,
                        vars: ctx.vars.clone(),
                        env: ctx.env.clone(),
                        temp_counter: then_ctx.temp_counter,
                        loop_depth: ctx.loop_depth,
                        raw_mem_depth: ctx.raw_mem_depth,
                    };
                    if let Some(ref p) = pred
                        && let Some(neg_p) = negate_predicate(p)
                    {
                        assume_predicate_refined(&mut else_ctx.env, &neg_p);
                    }
                    let else_res = self.check_expr(else_expr, &mut else_ctx);
                    ctx.temp_counter = else_ctx.temp_counter;

                    let then_div = then_res.ty == Type::Never;
                    let else_div = else_res.ty == Type::Never;
                    match (then_div, else_div) {
                        (true, false) => {
                            ctx.env = else_ctx.env;
                        }
                        (false, true) => {
                            ctx.env = then_ctx.env;
                        }
                        (false, false) => {
                            ctx.env = then_ctx.env.join(&else_ctx.env);
                        }
                        (true, true) => {}
                    }
                    if !(then_div && else_div) {
                        let existing_keys: Vec<String> = ctx.vars.keys().cloned().collect();
                        for k in existing_keys {
                            if let (Some(t_info), Some(e_info)) =
                                (then_ctx.vars.get(&k), else_ctx.vars.get(&k))
                            {
                                let (merged_ownership, merged_buf) = match (then_div, else_div) {
                                    (true, false) => {
                                        (e_info.ownership.clone(), e_info.buf_state.clone())
                                    }
                                    (false, true) => {
                                        (t_info.ownership.clone(), t_info.buf_state.clone())
                                    }
                                    _ => {
                                        let mo = match (&t_info.ownership, &e_info.ownership) {
                                            (OwnershipState::Moved { moved_at }, _) => {
                                                OwnershipState::Moved {
                                                    moved_at: moved_at.clone(),
                                                }
                                            }
                                            (_, OwnershipState::Moved { moved_at }) => {
                                                OwnershipState::Moved {
                                                    moved_at: moved_at.clone(),
                                                }
                                            }
                                            (
                                                OwnershipState::Initialized,
                                                OwnershipState::Initialized,
                                            ) => OwnershipState::Initialized,
                                        };
                                        let mb = match (&t_info.buf_state, &e_info.buf_state) {
                                            (Some(a), Some(b)) => Some(a.join(b)),
                                            _ => t_info.buf_state.clone(),
                                        };
                                        (mo, mb)
                                    }
                                };
                                let merged_unhandled = t_info
                                    .unhandled_err
                                    .clone()
                                    .or_else(|| e_info.unhandled_err.clone());
                                if let Some(dst) = ctx.vars.get_mut(&k) {
                                    dst.ownership = merged_ownership;
                                    dst.buf_state = merged_buf;
                                    dst.unhandled_err = merged_unhandled;
                                }
                            }
                        }
                    }

                    match (then_div, else_div) {
                        (true, true) => ExprResult::new(Type::Never),
                        (true, false) => else_res,
                        (false, true) => then_res,
                        (false, false) => {
                            let then_compat = expr_compatible_with_type(&then_res.ty, &else_res);
                            let else_compat = expr_compatible_with_type(&else_res.ty, &then_res);
                            if !then_compat && !else_compat {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    span.clone(),
                                    format!(
                                        "`if` branch type mismatch: expected `{}`, found `{}`",
                                        then_res.ty, else_res.ty
                                    ),
                                    "Both branches of an `if` expression must evaluate to compatible types.",
                                ));
                            }
                            let both_int = then_res.ty.is_int() && else_res.ty.is_int();
                            let result_ty = if then_compat || !else_compat {
                                then_res.ty
                            } else {
                                else_res.ty
                            };
                            if result_ty.is_int() {
                                let joined = if both_int {
                                    then_res.interval.join(else_res.interval)
                                } else {
                                    then_res.interval
                                };
                                ExprResult::with_interval(result_ty, joined)
                            } else {
                                ExprResult::new(result_ty)
                            }
                        }
                    }
                } else {
                    ctx.temp_counter = then_ctx.temp_counter;
                    if !types_compatible(&Type::Unit, &then_res.ty) {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "`if` without `else` must evaluate to `()`, found `{}`",
                                then_res.ty
                            ),
                            "An `if` expression without an `else` branch must return `()`.",
                        ));
                    }
                    if then_res.ty != Type::Never {
                        ctx.env = ctx.env.join(&then_ctx.env);
                        let existing_keys: Vec<String> = ctx.vars.keys().cloned().collect();
                        for k in existing_keys {
                            if let (Some(cur), Some(t_info)) =
                                (ctx.vars.get(&k), then_ctx.vars.get(&k))
                            {
                                let mo = match (&cur.ownership, &t_info.ownership) {
                                    (OwnershipState::Moved { moved_at }, _) => {
                                        OwnershipState::Moved {
                                            moved_at: moved_at.clone(),
                                        }
                                    }
                                    (_, OwnershipState::Moved { moved_at }) => {
                                        OwnershipState::Moved {
                                            moved_at: moved_at.clone(),
                                        }
                                    }
                                    (OwnershipState::Initialized, OwnershipState::Initialized) => {
                                        OwnershipState::Initialized
                                    }
                                };
                                let mb = match (&cur.buf_state, &t_info.buf_state) {
                                    (Some(a), Some(b)) => Some(a.join(b)),
                                    _ => cur.buf_state.clone(),
                                };
                                let mu = cur
                                    .unhandled_err
                                    .clone()
                                    .or_else(|| t_info.unhandled_err.clone());
                                if let Some(dst) = ctx.vars.get_mut(&k) {
                                    dst.ownership = mo;
                                    dst.buf_state = mb;
                                    dst.unhandled_err = mu;
                                }
                            }
                        }
                    }
                    ExprResult::new(Type::Unit)
                }
            }

            Expr::Fail { expr, span } => {
                if let Expr::Place(p) = expr.as_ref()
                    && p.fields.is_empty()
                    && let Some(info) = ctx.vars.get_mut(&p.root)
                {
                    info.unhandled_err = None;
                }
                let err_res = self.check_expr(expr, ctx);
                self.consume_if_move_only(expr, &err_res.ty, span, ctx);
                match &ctx.func.ret_ty {
                    Type::Fallible { err: fn_err, .. } => {
                        if !types_compatible(fn_err, &err_res.ty) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "`fail` error type mismatch: expected `{fn_err}`, found `{}`",
                                    err_res.ty
                                ),
                                "Failed error value must match the enclosing function's `! Err` type.",
                            ));
                        }
                    }
                    _ => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E2003InvalidErrorPropagation,
                                span.clone(),
                                format!(
                                    "cannot use `fail` in non-fallible function `{}`",
                                    ctx.func.name
                                ),
                                format!(
                                    "Function `{}` returns `{}`, which cannot fail with `{}`.",
                                    ctx.func.name, ctx.func.ret_ty, err_res.ty
                                ),
                            )
                            .with_suggestion(format!(
                                "change return type to `{} ! {}`",
                                ctx.func.ret_ty, err_res.ty
                            )),
                        );
                    }
                }
                ExprResult::new(Type::Never)
            }

            Expr::Cast { expr, ty, span } => {
                self.validate_type_exists(ty, span);
                let src_res = self.check_expr(expr, ctx);
                if src_res.ty == Type::Never {
                    return ExprResult::new(Type::Never);
                }
                if src_res.ty.is_int() && matches!(ty, Type::RawPtr { .. }) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "cannot cast integer `{}` to raw pointer `{ty}` with `as`",
                                src_res.ty
                            ),
                            "Integer-to-pointer `as` casts are forbidden; use `@int_to_ptr.[*T](addr)` inside a `raw(Mem)` block.",
                        )
                        .with_suggestion(format!(
                            "use `@int_to_ptr.[{ty}](...)` inside `raw(Mem) {{ ... }}`"
                        )),
                    );
                    return ExprResult::new(ty.clone());
                }
                if matches!(src_res.ty, Type::RawPtr { .. }) && ty.is_int() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "cannot cast raw pointer `{}` to integer `{ty}` with `as`",
                                src_res.ty
                            ),
                            "Pointer-to-integer `as` casts are forbidden; use `@ptr_to_int(ptr)` inside a `raw(Mem)` block.",
                        )
                        .with_suggestion("use `@ptr_to_int(...)` inside `raw(Mem) { ... }`"),
                    );
                    return ExprResult::new(ty.clone());
                }
                if !src_res.ty.is_primitive_scalar() || !ty.is_primitive_scalar() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!("cannot cast `{}` as `{ty}`", src_res.ty),
                        "Primitive `as` casts are only supported between scalar primitive types (integers, floats, and `bool`).",
                    ));
                    return ExprResult::new(ty.clone());
                }
                let interval = if ty.is_int() {
                    let target_bounds = default_interval_for_type(ty);
                    if src_res.ty == Type::Bool {
                        Interval::range(0, 1).meet(target_bounds)
                    } else if src_res.ty.is_int() {
                        let src_interval = src_res
                            .interval
                            .meet(default_interval_for_type(&src_res.ty));
                        if interval_contained_in(src_interval, target_bounds) {
                            src_interval
                        } else {
                            target_bounds
                        }
                    } else {
                        target_bounds
                    }
                } else {
                    Interval::top()
                };
                ExprResult::with_interval(ty.clone(), interval)
            }

            Expr::RawBlock {
                caps,
                stmts,
                tail,
                span,
            } => {
                if caps.is_empty() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2006UnscopedRaw,
                            span.clone(),
                            "unscoped `raw { ... }` block is forbidden",
                            "Fermix forbids monolithic `raw` blocks; declare fine-grained raw capabilities such as `raw(Mem)`, `raw(Asm)`, or `raw(FFI)`.",
                        )
                        .with_suggestion(
                            "specify explicit raw capabilities, e.g. `raw(Mem) { ... }`",
                        ),
                    );
                } else {
                    for raw_cap in caps {
                        if let Some(canonical) = parse_raw_capability_name(raw_cap) {
                            let allowed = match canonical {
                                Capability::Ffi => {
                                    ctx.func.name == "main"
                                        || has_ffi_capability(&ctx.func.using)
                                        || self.is_trusted_std_context(ctx.func)
                                }
                                Capability::Mem => has_mem_capability(&ctx.func.using),
                                Capability::Asm => has_asm_capability(&ctx.func.using),
                                _ => false,
                            };
                            if !allowed {
                                let cap_name = canonical.as_str();
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        DiagnosticCode::E2007MissingRawCapability,
                                        span.clone(),
                                        format!(
                                            "`raw({cap_name})` requires explicit `using({cap_name})` capability in `{}`",
                                            ctx.func.name
                                        ),
                                        format!(
                                            "Raw capability `{cap_name}` is never granted implicitly; the enclosing function must declare `using({cap_name})`."
                                        ),
                                    )
                                    .with_suggestion(format!(
                                        "add `using({cap_name})` to the signature of `{}`",
                                        ctx.func.name
                                    )),
                                );
                            }
                        } else {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E2006UnscopedRaw,
                                    span.clone(),
                                    format!(
                                        "unknown raw capability `{raw_cap}` in `raw(...)`"
                                    ),
                                    "Supported fine-grained raw capabilities are `Mem`, `Asm`, and `FFI`.",
                                )
                                .with_suggestion(
                                    "replace with a supported raw capability: `Mem`, `Asm`, or `FFI`",
                                ),
                            );
                        }
                    }
                }
                let grants_mem = caps
                    .iter()
                    .any(|c| parse_raw_capability_name(c) == Some(Capability::Mem));
                let mut block_ctx = FnContext {
                    func: ctx.func,
                    vars: ctx.vars.clone(),
                    env: ctx.env.clone(),
                    temp_counter: ctx.temp_counter,
                    loop_depth: ctx.loop_depth,
                    raw_mem_depth: ctx.raw_mem_depth + usize::from(grants_mem),
                };
                self.check_stmts(stmts, &mut block_ctx);
                let terminates = block_always_terminates(stmts);
                let res = if let Some(tail_expr) = tail {
                    let tail_res = self.check_expr(tail_expr, &mut block_ctx);
                    if terminates {
                        ExprResult::new(Type::Never)
                    } else {
                        tail_res
                    }
                } else if terminates {
                    ExprResult::new(Type::Never)
                } else {
                    ExprResult::new(Type::Unit)
                };
                ctx.temp_counter = block_ctx.temp_counter;
                for (name, info) in &mut ctx.vars {
                    if let Some(b_info) = block_ctx.vars.get(name) {
                        info.ownership = b_info.ownership.clone();
                        info.buf_state = b_info.buf_state.clone();
                        info.unhandled_err = b_info.unhandled_err.clone();
                    }
                }
                res
            }

            Expr::MemIntrinsic { kind, span } => {
                let intrinsic_name = match kind {
                    MemIntrinsicKind::PtrOf { .. } => "@ptr_of",
                    MemIntrinsicKind::PtrMut { .. } => "@ptr_mut",
                    MemIntrinsicKind::IntToPtr { .. } => "@int_to_ptr",
                    MemIntrinsicKind::PtrToInt { .. } => "@ptr_to_int",
                    MemIntrinsicKind::VolatileRead { .. } => "@volatile_read",
                    MemIntrinsicKind::VolatileWrite { .. } => "@volatile_write",
                };
                if ctx.raw_mem_depth == 0 {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2007MissingRawCapability,
                            span.clone(),
                            format!(
                                "`{intrinsic_name}` requires an enclosing `raw(Mem)` block in `{}`",
                                ctx.func.name
                            ),
                            "Low-level pointer and volatile MMIO intrinsics are only permitted inside a `raw(Mem) { ... }` block in a function declaring `using(Mem)`.",
                        )
                        .with_suggestion(format!(
                            "wrap `{intrinsic_name}(...)` in `raw(Mem) {{ ... }}` and declare `using(Mem)` on `{}`",
                            ctx.func.name
                        )),
                    );
                }
                match kind {
                    MemIntrinsicKind::PtrOf { expr } => {
                        let inner_res = self.check_expr(expr, ctx);
                        ExprResult::new(Type::RawPtr {
                            mutable: false,
                            inner: Box::new(inner_res.ty),
                        })
                    }
                    MemIntrinsicKind::PtrMut { expr, is_inout } => {
                        if !*is_inout {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1007CallSignatureMismatch,
                                    span.clone(),
                                    "`@ptr_mut` requires `inout` argument mode",
                                    "Taking a mutable raw pointer requires explicit `inout` exclusivity at the call site.",
                                )
                                .with_suggestion("pass the argument as `@ptr_mut(inout x)`"),
                            );
                        }
                        if let Some(place) = extract_place(expr) {
                            let inner_ty = self.check_place_inout(place, span, ctx);
                            ExprResult::new(Type::RawPtr {
                                mutable: true,
                                inner: Box::new(inner_ty),
                            })
                        } else {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1008ImmutableMutation,
                                    span.clone(),
                                    "`@ptr_mut` argument must be a mutable place expression",
                                    "Temporary rvalues cannot be borrowed `inout` to obtain a `*var T` pointer.",
                                )
                                .with_suggestion("bind the value to a `var` variable first"),
                            );
                            let inner_res = self.check_expr(expr, ctx);
                            ExprResult::new(Type::RawPtr {
                                mutable: true,
                                inner: Box::new(inner_res.ty),
                            })
                        }
                    }
                    MemIntrinsicKind::IntToPtr { target_ty, addr } => {
                        self.validate_type_exists(target_ty, span);
                        let addr_res = self.check_expr(addr, ctx);
                        if addr_res.ty != Type::Never && !addr_res.ty.is_int() {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "`@int_to_ptr` expects an integer address, found `{}`",
                                    addr_res.ty
                                ),
                                "Pass an integer address (such as `usize` or `u64`) to `@int_to_ptr`.",
                            ));
                        }
                        let ptr_ty = match target_ty {
                            Type::RawPtr { .. } => target_ty.clone(),
                            other => Type::RawPtr {
                                mutable: false,
                                inner: Box::new(other.clone()),
                            },
                        };
                        ExprResult::new(ptr_ty)
                    }
                    MemIntrinsicKind::PtrToInt { ptr } => {
                        let ptr_res = self.check_expr(ptr, ctx);
                        if ptr_res.ty != Type::Never && !matches!(ptr_res.ty, Type::RawPtr { .. }) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "`@ptr_to_int` expects a raw pointer `*T` or `*var T`, found `{}`",
                                    ptr_res.ty
                                ),
                                "Pass a raw pointer value to `@ptr_to_int`.",
                            ));
                        }
                        ExprResult::with_interval(
                            Type::Usize,
                            default_interval_for_type(&Type::Usize),
                        )
                    }
                    MemIntrinsicKind::VolatileRead { val_ty, ptr } => {
                        self.validate_type_exists(val_ty, span);
                        let ptr_res = self.check_expr(ptr, ctx);
                        if ptr_res.ty != Type::Never {
                            match &ptr_res.ty {
                                Type::RawPtr { inner, .. } => {
                                    if !types_compatible(val_ty, inner) {
                                        self.diagnostics.push(Diagnostic::error(
                                            DiagnosticCode::E1006TypeMismatch,
                                            span.clone(),
                                            format!(
                                                "`@volatile_read.[{val_ty}]` expected pointer to `{val_ty}`, found `{}`",
                                                ptr_res.ty
                                            ),
                                            "The pointer element type must match the type argument `T` of `@volatile_read.[T]`.",
                                        ));
                                    }
                                }
                                other => {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1006TypeMismatch,
                                        span.clone(),
                                        format!(
                                            "`@volatile_read.[{val_ty}]` expects a raw pointer `*{val_ty}` or `*var {val_ty}`, found `{other}`"
                                        ),
                                        "Pass a raw pointer to `@volatile_read`.",
                                    ));
                                }
                            }
                        }
                        ExprResult::with_interval(val_ty.clone(), default_interval_for_type(val_ty))
                    }
                    MemIntrinsicKind::VolatileWrite { val_ty, ptr, value } => {
                        self.validate_type_exists(val_ty, span);
                        let ptr_res = self.check_expr(ptr, ctx);
                        if ptr_res.ty != Type::Never {
                            match &ptr_res.ty {
                                Type::RawPtr {
                                    mutable: true,
                                    inner,
                                } => {
                                    if !types_compatible(val_ty, inner) {
                                        self.diagnostics.push(Diagnostic::error(
                                            DiagnosticCode::E1006TypeMismatch,
                                            span.clone(),
                                            format!(
                                                "`@volatile_write.[{val_ty}]` expected `*var {val_ty}`, found `{}`",
                                                ptr_res.ty
                                            ),
                                            "The pointer element type must match the type argument `T` of `@volatile_write.[T]`.",
                                        ));
                                    }
                                }
                                Type::RawPtr { mutable: false, .. } => {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1006TypeMismatch,
                                        span.clone(),
                                        format!(
                                            "`@volatile_write.[{val_ty}]` requires a mutable raw pointer `*var {val_ty}`, found `{}`",
                                            ptr_res.ty
                                        ),
                                        "Cannot write through a read-only `*T` raw pointer; use `*var T`.",
                                    ));
                                }
                                other => {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1006TypeMismatch,
                                        span.clone(),
                                        format!(
                                            "`@volatile_write.[{val_ty}]` expects `*var {val_ty}`, found `{other}`"
                                        ),
                                        "Pass a mutable raw pointer `*var T` to `@volatile_write`.",
                                    ));
                                }
                            }
                        }
                        let val_res = self.check_expr(value, ctx);
                        if val_res.ty != Type::Never && !types_compatible(val_ty, &val_res.ty) {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                span.clone(),
                                format!(
                                    "`@volatile_write.[{val_ty}]` expected value of type `{val_ty}`, found `{}`",
                                    val_res.ty
                                ),
                                "The value written by `@volatile_write.[T]` must have type `T`.",
                            ));
                        }
                        ExprResult::new(Type::Unit)
                    }
                }
            }

            Expr::ArithIntrinsic {
                kind,
                int_ty,
                args,
                out_is_inout,
                span,
            } => {
                let iname = kind.display_name();
                let is_fixed_int = matches!(
                    int_ty,
                    Type::I8
                        | Type::I16
                        | Type::I32
                        | Type::I64
                        | Type::U8
                        | Type::U16
                        | Type::U32
                        | Type::U64
                );
                if !is_fixed_int {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "`{iname}` requires a fixed-width integer type argument `.[T]` (i8/i16/i32/i64/u8/u16/u32/u64), found `{int_ty}`"
                            ),
                            "Specify a fixed-width integer type argument such as `.[u8]` or `.[i32]`.",
                        ),
                    );
                }

                let expected = kind.expected_arity();
                if args.len() != expected {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1007CallSignatureMismatch,
                        span.clone(),
                        format!(
                            "`{iname}` expects {expected} argument(s), found {}",
                            args.len()
                        ),
                        "Pass the exact number of arguments required by the arithmetic intrinsic.",
                    ));
                }

                let val_arg_count = if kind.is_checked() { 2 } else { expected };
                let mut arg_results: Vec<ExprResult> = Vec::with_capacity(args.len());
                for (idx, arg) in args.iter().enumerate() {
                    if kind.is_checked() && idx == 2 {
                        if !*out_is_inout {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1007CallSignatureMismatch,
                                    arg.span().clone(),
                                    format!(
                                        "`{iname}` requires `inout` on its 3rd output argument"
                                    ),
                                    "Explicitly pass the output destination as `inout out`.",
                                )
                                .with_suggestion("pass the 3rd argument as `inout out`"),
                            );
                        }
                        if let Some(place) = extract_place(arg) {
                            let place_ty = self.check_place_inout(place, arg.span(), ctx);
                            if is_fixed_int
                                && place_ty != Type::Never
                                && !types_compatible(int_ty, &place_ty)
                            {
                                self.diagnostics.push(Diagnostic::error(
                                    DiagnosticCode::E1006TypeMismatch,
                                    arg.span().clone(),
                                    format!(
                                        "`{iname}.[{int_ty}]` output argument expected `{int_ty}`, found `{place_ty}`"
                                    ),
                                    "The `inout` destination variable must match the intrinsic integer type `T`.",
                                ));
                            }
                            for prev in args.iter().take(2) {
                                if let Some(prev_place) = extract_place(prev)
                                    && prev_place.overlaps(place)
                                {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1003AliasingViolation,
                                        arg.span().clone(),
                                        format!(
                                            "`{}` cannot be both read and passed `inout` in `{iname}`",
                                            place.root
                                        ),
                                        "Bind the input or output to a separate variable to preserve exclusivity.",
                                    ));
                                }
                            }
                            arg_results.push(ExprResult::new(place_ty));
                        } else {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    DiagnosticCode::E1008ImmutableMutation,
                                    arg.span().clone(),
                                    format!("`{iname}` 3rd argument must be a mutable place expression"),
                                    "Temporary rvalues cannot receive checked arithmetic output via `inout`.",
                                )
                                .with_suggestion("bind a `var` destination variable first"),
                            );
                            arg_results.push(self.check_expr(arg, ctx));
                        }
                    } else if idx < val_arg_count {
                        let res = self.check_expr(arg, ctx);
                        if is_fixed_int
                            && res.ty != Type::Never
                            && !types_compatible(int_ty, &res.ty)
                        {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E1006TypeMismatch,
                                arg.span().clone(),
                                format!(
                                    "`{iname}.[{int_ty}]` argument {} expected `{int_ty}`, found `{}`",
                                    idx + 1,
                                    res.ty
                                ),
                                "All operands to a three-state arithmetic intrinsic must match `T`.",
                            ));
                        }
                        arg_results.push(res);
                    } else {
                        arg_results.push(self.check_expr(arg, ctx));
                    }
                }

                if kind.is_checked() {
                    ExprResult::new(Type::Bool)
                } else if is_fixed_int {
                    let mut iv = default_interval_for_type(int_ty);
                    if *kind == ArithIntrinsicKind::SatClamp
                        && arg_results.len() == 3
                        && let (Some(lo_min), Some(hi_max)) =
                            (arg_results[1].interval.min, arg_results[2].interval.max)
                        && lo_min <= hi_max
                    {
                        let lo = iv.min.map_or(lo_min, |m| m.max(lo_min));
                        let hi = iv.max.map_or(hi_max, |m| m.min(hi_max));
                        if lo <= hi {
                            iv = Interval::range(lo, hi);
                        }
                    }
                    ExprResult::with_interval(int_ty.clone(), iv)
                } else {
                    ExprResult::new(Type::Never)
                }
            }

            Expr::BitfieldIntrinsic {
                kind,
                int_ty,
                args,
                span,
            } => {
                let iname = match kind {
                    BitfieldIntrinsicKind::Get => "@bf_get",
                    BitfieldIntrinsicKind::Set => "@bf_set",
                };
                let backing_bits = unsigned_fixed_bits(int_ty);
                if backing_bits.is_none() {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!(
                            "`{iname}` requires an unsigned fixed-width integer type `.[u8|u16|u32|u64]`, found `{int_ty}`"
                        ),
                        "Bitfield backing storage must be unsigned `u8`, `u16`, `u32`, or `u64`.",
                    ));
                }
                let expected_arity = match kind {
                    BitfieldIntrinsicKind::Get => 3,
                    BitfieldIntrinsicKind::Set => 4,
                };
                if args.len() != expected_arity {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1007CallSignatureMismatch,
                        span.clone(),
                        format!(
                            "`{iname}` expects {expected_arity} argument(s), found {}",
                            args.len()
                        ),
                        "Pass `(raw, offset, width)` to `@bf_get` or `(raw, offset, width, val)` to `@bf_set`.",
                    ));
                }
                let mut res_list: Vec<ExprResult> = Vec::with_capacity(args.len());
                for arg in args {
                    res_list.push(self.check_expr(arg, ctx));
                }
                if let Some(bits) = backing_bits
                    && res_list.len() >= 3
                {
                    if res_list[0].ty != Type::Never && !types_compatible(int_ty, &res_list[0].ty) {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            args[0].span().clone(),
                            format!(
                                "`{iname}.[{int_ty}]` 1st argument expected `{int_ty}`, found `{}`",
                                res_list[0].ty
                            ),
                            "Backing register value must match `T`.",
                        ));
                    }
                    let off_const = match (res_list[1].interval.min, res_list[1].interval.max) {
                        (Some(a), Some(b)) if a == b => Some(a),
                        _ => None,
                    };
                    let width_const = match (res_list[2].interval.min, res_list[2].interval.max) {
                        (Some(a), Some(b)) if a == b => Some(a),
                        _ => None,
                    };
                    match (off_const, width_const) {
                        (Some(off), Some(width))
                            if off >= 0 && width >= 1 && off + width <= bits as i128 =>
                        {
                            let max_val: i128 = if width == 64 {
                                u64::MAX as i128
                            } else {
                                (1i128 << width) - 1
                            };
                            if *kind == BitfieldIntrinsicKind::Set && res_list.len() >= 4 {
                                if res_list[3].ty != Type::Never
                                    && !types_compatible(int_ty, &res_list[3].ty)
                                {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E1006TypeMismatch,
                                        args[3].span().clone(),
                                        format!(
                                            "`@bf_set.[{int_ty}]` value expected `{int_ty}`, found `{}`",
                                            res_list[3].ty
                                        ),
                                        "Bitfield value must match backing integer type `T`.",
                                    ));
                                }
                                if let (Some(vlo), Some(vhi)) =
                                    (res_list[3].interval.min, res_list[3].interval.max)
                                    && vlo == vhi
                                    && (vlo < 0 || vlo > max_val)
                                {
                                    self.diagnostics.push(Diagnostic::error(
                                        DiagnosticCode::E3003InvalidBufOp,
                                        args[3].span().clone(),
                                        format!(
                                            "constant `{vlo}` exceeds {width}-bit field capacity (max {max_val}) in `@bf_set`"
                                        ),
                                        "Constant bitfield writes must fit within `[0, 2^width - 1]`.",
                                    ));
                                }
                                return ExprResult::with_interval(
                                    int_ty.clone(),
                                    default_interval_for_type(int_ty),
                                );
                            }
                            return ExprResult::with_interval(
                                int_ty.clone(),
                                Interval::range(0, max_val),
                            );
                        }
                        _ => {
                            self.diagnostics.push(Diagnostic::error(
                                DiagnosticCode::E3003InvalidBufOp,
                                span.clone(),
                                format!(
                                    "`{iname}.[{int_ty}]` requires constant `offset >= 0`, `width >= 1`, and `offset + width <= {bits}`"
                                ),
                                "Bitfield offset and width must be compile-time constants within the backing integer width.",
                            ));
                        }
                    }
                }
                if backing_bits.is_some() {
                    ExprResult::with_interval(int_ty.clone(), default_interval_for_type(int_ty))
                } else {
                    ExprResult::new(Type::Never)
                }
            }

            Expr::MmioIntrinsic { kind, span } => match kind {
                MmioIntrinsicKind::Bind {
                    val_ty,
                    addr,
                    access,
                } => {
                    if unsigned_fixed_bits(val_ty).is_none() {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            format!(
                                "`@mmio` requires an unsigned fixed-width register type `.[u8|u16|u32|u64]`, found `{val_ty}`"
                            ),
                            "MMIO registers must use fixed-width unsigned types (`u8`/`u16`/`u32`/`u64`).",
                        ));
                    }
                    if access.is_none() {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            span.clone(),
                            "`@mmio` access mode must be `RO`, `WO`, or `RW`",
                            "Specify `RO`, `WO`, or `RW` as the 2nd argument to `@mmio`.",
                        ));
                    }
                    let addr_res = self.check_expr(addr, ctx);
                    if addr_res.ty != Type::Never && !addr_res.ty.is_int() {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            addr.span().clone(),
                            format!(
                                "`@mmio` expects an integer address, found `{}`",
                                addr_res.ty
                            ),
                            "Pass a `usize`/`u64` address to `@mmio`.",
                        ));
                    }
                    ExprResult::with_interval(Type::Usize, default_interval_for_type(&Type::Usize))
                }
                MmioIntrinsicKind::Read {
                    val_ty,
                    reg_name,
                    reg_expr,
                } => {
                    if ctx.raw_mem_depth == 0 {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E2007MissingRawCapability,
                            span.clone(),
                            format!(
                                "`@mmio_read` requires an enclosing `raw(Mem)` block in `{}`",
                                ctx.func.name
                            ),
                            "Hardware MMIO reads require `raw(Mem)` and `using(Mem)`.",
                        ));
                    }
                    let mut resolved_access: Option<MmioAccess> = None;
                    let mut resolved_ty: Option<Type> = val_ty.clone();
                    if let Some(rname) = reg_name {
                        if let Some(spec) = self.mmio_regs.get(rname) {
                            resolved_access = Some(spec.access);
                            if resolved_ty.is_none() {
                                resolved_ty = Some(spec.val_ty.clone());
                            }
                        } else if let Some((acc, rty)) = self.current_mmio_locals.get(rname) {
                            resolved_access = Some(*acc);
                            if resolved_ty.is_none() {
                                resolved_ty = Some(rty.clone());
                            }
                            let _ = self.check_expr(reg_expr, ctx);
                        } else {
                            let _ = self.check_expr(reg_expr, ctx);
                        }
                    } else {
                        let _ = self.check_expr(reg_expr, ctx);
                    }
                    if resolved_access == Some(MmioAccess::Wo) {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            format!(
                                "cannot read from write-only (`WO`) MMIO register `{}`",
                                reg_name.as_deref().unwrap_or("<mmio>")
                            ),
                            "`WO` MMIO registers forbid reads at compile time.",
                        ));
                    }
                    let ret_ty = resolved_ty.unwrap_or(Type::U32);
                    ExprResult::with_interval(ret_ty.clone(), default_interval_for_type(&ret_ty))
                }
                MmioIntrinsicKind::Write {
                    val_ty,
                    reg_name,
                    reg_expr,
                    value,
                } => {
                    if ctx.raw_mem_depth == 0 {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E2007MissingRawCapability,
                            span.clone(),
                            format!(
                                "`@mmio_write` requires an enclosing `raw(Mem)` block in `{}`",
                                ctx.func.name
                            ),
                            "Hardware MMIO writes require `raw(Mem)` and `using(Mem)`.",
                        ));
                    }
                    let mut resolved_access: Option<MmioAccess> = None;
                    let mut resolved_ty: Option<Type> = val_ty.clone();
                    if let Some(rname) = reg_name {
                        if let Some(spec) = self.mmio_regs.get(rname) {
                            resolved_access = Some(spec.access);
                            if resolved_ty.is_none() {
                                resolved_ty = Some(spec.val_ty.clone());
                            }
                        } else if let Some((acc, rty)) = self.current_mmio_locals.get(rname) {
                            resolved_access = Some(*acc);
                            if resolved_ty.is_none() {
                                resolved_ty = Some(rty.clone());
                            }
                            let _ = self.check_expr(reg_expr, ctx);
                        } else {
                            let _ = self.check_expr(reg_expr, ctx);
                        }
                    } else {
                        let _ = self.check_expr(reg_expr, ctx);
                    }
                    if resolved_access == Some(MmioAccess::Ro) {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1008ImmutableMutation,
                            span.clone(),
                            format!(
                                "cannot write to read-only (`RO`) MMIO register `{}`",
                                reg_name.as_deref().unwrap_or("<mmio>")
                            ),
                            "`RO` MMIO registers forbid writes at compile time.",
                        ));
                    }
                    let val_res = self.check_expr(value, ctx);
                    if let Some(ref exp_ty) = resolved_ty
                        && val_res.ty != Type::Never
                        && !expr_compatible_with_type(exp_ty, &val_res)
                    {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1006TypeMismatch,
                            value.span().clone(),
                            format!(
                                "`@mmio_write` expected `{exp_ty}`, found `{}`",
                                val_res.ty
                            ),
                            "Value written to an MMIO register must match its fixed-width unsigned type.",
                        ));
                    }
                    ExprResult::new(Type::Unit)
                }
            },
        }
    }

    fn check_call(
        &mut self,
        callee_name: &str,
        args: &[crate::hir::Arg],
        span: &Span,
        ctx: &mut FnContext<'a>,
    ) -> ExprResult {
        let callee_owned: Option<FnDef> = self
            .functions
            .get(callee_name)
            .copied()
            .cloned()
            .or_else(|| {
                self.subscript_sigs
                    .iter()
                    .find(|s| s.name == callee_name)
                    .cloned()
            });
        let Some(callee) = callee_owned else {
            if is_thread_spawn_callee(callee_name) || is_thread_transfer_primitive(callee_name) {
                if is_thread_spawn_callee(callee_name) && !has_spawn_capability(&ctx.func.using) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E5002MissingSpawnCapability,
                            span.clone(),
                            format!(
                                "call to `{callee_name}` requires capability `using (Spawn)`, which is not available in `{}`",
                                ctx.func.name
                            ),
                            "ADR-12 requires explicit `using (Spawn)` capability for thread spawning and parallel execution (never implicitly granted, even to `main`).",
                        )
                        .with_suggestion(format!(
                            "add `using (Spawn)` to the signature of `{}`",
                            ctx.func.name
                        )),
                    );
                }
                let is_transfer = is_thread_transfer_primitive(callee_name);
                for (idx, arg) in args.iter().enumerate() {
                    let arg_res = match arg.mode {
                        ArgMode::Let => self.check_expr(&arg.expr, ctx),
                        ArgMode::Inout => {
                            if let Some(place) = extract_place(&arg.expr) {
                                let ty = self.check_place_inout(place, &arg.span, ctx);
                                ExprResult::new(ty)
                            } else {
                                self.check_expr(&arg.expr, ctx)
                            }
                        }
                        ArgMode::Sink => {
                            if let Some(place) = extract_place(&arg.expr) {
                                self.check_place_sink(place, &arg.span, ctx)
                            } else {
                                self.check_expr(&arg.expr, ctx)
                            }
                        }
                    };
                    if is_transfer
                        && !is_spawn_fn_ptr_arg(callee_name, idx, args.len(), None, &arg_res.ty)
                    {
                        self.check_thread_transfer_arg(callee_name, arg, &arg_res.ty, false, ctx);
                    }
                }
                let ret = if callee_name.starts_with("fmx_thread_spawn")
                    || callee_name.starts_with("fmx_chan_send")
                    || callee_name == "spawn_i64"
                {
                    Type::I64
                } else {
                    Type::Unit
                };
                return ExprResult::new(ret);
            }
            if callee_name.starts_with("@saturating_") || callee_name.starts_with("@wrapping_") {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E1005UndefinedSymbol,
                    span.clone(),
                    format!(
                        "removed arithmetic alias `{callee_name}`: use canonical short name `@sat_*` or `@wrap_*`"
                    ),
                    "Long-name arithmetic aliases `@saturating_*` and `@wrapping_*` were removed in favor of `@sat_*` and `@wrap_*`.",
                ));
            } else {
                self.diagnostics.push(Diagnostic::error(
                    DiagnosticCode::E1005UndefinedSymbol,
                    span.clone(),
                    format!("undefined function `{callee_name}`"),
                    "Called function is not declared in this module.",
                ));
            }
            for arg in args {
                self.check_expr(&arg.expr, ctx);
            }
            return ExprResult::new(Type::Never);
        };
        let callee = &callee;

        // 1. Capability (`using`) check, including explicit `FFI` and `Spawn` requirements.
        let caller_has_ffi = ctx.func.name == "main"
            || has_ffi_capability(&ctx.func.using)
            || self.is_trusted_std_context(ctx.func);
        let caller_has_spawn = has_spawn_capability(&ctx.func.using);
        let mut ffi_checked = false;
        let mut spawn_checked = false;
        for req_cap in &callee.using {
            if is_ffi_capability(req_cap) {
                ffi_checked = true;
                if !caller_has_ffi {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E2004MissingFfiCapability,
                            span.clone(),
                            format!(
                                "call to `{callee_name}` requires capability `using (FFI)`, which is not available in `{}`",
                                ctx.func.name
                            ),
                            format!(
                                "Fermix enforces explicit FFI capability propagation; `{callee_name}` requires `using (FFI)`."
                            ),
                        )
                        .with_related(
                            callee.span.clone(),
                            format!("`{callee_name}` requires `using (FFI)` here"),
                        )
                        .with_suggestion(format!(
                            "add `using (FFI)` to the signature of `{}`",
                            ctx.func.name
                        )),
                    );
                }
                continue;
            }
            if is_spawn_capability(req_cap) {
                spawn_checked = true;
                if !caller_has_spawn {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E5002MissingSpawnCapability,
                            span.clone(),
                            format!(
                                "call to `{callee_name}` requires capability `using (Spawn)`, which is not available in `{}`",
                                ctx.func.name
                            ),
                            format!(
                                "ADR-12 enforces explicit `using (Spawn)` capability propagation; `{callee_name}` requires `using (Spawn)` (never implicitly granted to `main`)."
                            ),
                        )
                        .with_related(
                            callee.span.clone(),
                            format!("`{callee_name}` requires `using (Spawn)` here"),
                        )
                        .with_suggestion(format!(
                            "add `using (Spawn)` to the signature of `{}`",
                            ctx.func.name
                        )),
                    );
                }
                continue;
            }
            if !ctx.func.using.contains(req_cap) {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E2001MissingCapability,
                        span.clone(),
                        format!(
                            "call to `{callee_name}` requires capability `using {req_cap}`, which is not available in `{}`",
                            ctx.func.name
                        ),
                        format!(
                            "Fermix enforces explicit capability propagation; `{callee_name}` declares `using {req_cap}`."
                        ),
                    )
                    .with_related(
                        callee.span.clone(),
                        format!("`{callee_name}` requires `using {req_cap}` here"),
                    )
                    .with_suggestion(format!(
                        "add `using {req_cap}` to the signature of `{}`",
                        ctx.func.name
                    )),
                );
            }
        }
        if callee.abi == FnAbi::ExternC && !ffi_checked && !caller_has_ffi {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E2004MissingFfiCapability,
                    span.clone(),
                    format!(
                        "call to `extern \"C\"` function `{callee_name}` requires capability `using (FFI)`, which is not available in `{}`",
                        ctx.func.name
                    ),
                    "Calling a foreign `extern \"C\"` function requires explicit `using (FFI)` capability on non-`main` callers.",
                )
                .with_related(
                    callee.span.clone(),
                    format!("`{callee_name}` is declared `extern \"C\"` here"),
                )
                .with_suggestion(format!(
                    "add `using (FFI)` to the signature of `{}`",
                    ctx.func.name
                )),
            );
        }
        if is_thread_spawn_callee(callee_name) && !spawn_checked && !caller_has_spawn {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E5002MissingSpawnCapability,
                    span.clone(),
                    format!(
                        "call to `{callee_name}` requires capability `using (Spawn)`, which is not available in `{}`",
                        ctx.func.name
                    ),
                    "ADR-12 requires explicit `using (Spawn)` capability for thread spawning and parallel execution (never implicitly granted, even to `main`).",
                )
                .with_related(
                    callee.span.clone(),
                    format!("`{callee_name}` is declared here"),
                )
                .with_suggestion(format!(
                    "add `using (Spawn)` to the signature of `{}`",
                    ctx.func.name
                )),
            );
        }

        // 2. Arity check.
        if args.len() != callee.params.len() {
            self.diagnostics.push(Diagnostic::error(
                DiagnosticCode::E1007CallSignatureMismatch,
                span.clone(),
                format!(
                    "`{callee_name}` expects {} argument(s), but {} provided",
                    callee.params.len(),
                    args.len()
                ),
                "Argument count must match the callee's parameter list.",
            ));
        }

        // 3. Exclusivity / aliasing check across all argument pairs in the same call.
        let arg_places: Vec<(Option<&Place>, ArgMode)> = args
            .iter()
            .map(|a| match &a.expr {
                Expr::MemIntrinsic {
                    kind: MemIntrinsicKind::PtrMut { expr, .. },
                    ..
                } => (extract_place(expr), ArgMode::Inout),
                _ => (extract_place(&a.expr), a.mode),
            })
            .collect();
        for i in 0..args.len() {
            let (Some(p1), m1) = arg_places[i] else {
                continue;
            };
            for j in (i + 1)..args.len() {
                let (Some(p2), m2) = arg_places[j] else {
                    continue;
                };
                if !p1.overlaps(p2) {
                    continue;
                }
                match (m1, m2) {
                    (ArgMode::Inout, ArgMode::Inout) => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1003AliasingViolation,
                                args[j].span.clone(),
                                format!(
                                    "double mutable aliasing of `{}` in call to `{callee_name}`",
                                    p2.display_path()
                                ),
                                "Law of Exclusivity forbids passing overlapping places as `inout` twice in the same call.",
                            )
                            .with_related(
                                args[i].span.clone(),
                                format!("first `inout` borrow of `{}` occurs here", p1.display_path()),
                            )
                            .with_suggestion("pass distinct variables or disjoint struct fields"),
                        );
                    }
                    (ArgMode::Inout, other) | (other, ArgMode::Inout) => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1003AliasingViolation,
                                args[j].span.clone(),
                                format!(
                                    "simultaneous `inout` and `{}` access to `{}` in call to `{callee_name}`",
                                    other.as_str(),
                                    p2.display_path()
                                ),
                                "Law of Exclusivity forbids aliasing an `inout` borrow with any other access to the same value.",
                            )
                            .with_related(
                                args[i].span.clone(),
                                format!("conflicting access to `{}` occurs here", p1.display_path()),
                            )
                            .with_suggestion("clone or copy the value into a temporary before the call"),
                        );
                    }
                    (ArgMode::Sink, ArgMode::Sink) => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1002UseAfterMove,
                                args[j].span.clone(),
                                format!(
                                    "cannot `sink` `{}` twice in the same call to `{callee_name}`",
                                    p2.display_path()
                                ),
                                "A value can only be moved once.",
                            )
                            .with_related(
                                args[i].span.clone(),
                                format!("first `sink` move of `{}` occurs here", p1.display_path()),
                            ),
                        );
                    }
                    _ => {}
                }
            }
        }

        // 4. Evaluate arguments, check modes & types, and build contract substitution map.
        let mut var_subst: BTreeMap<String, ContractTerm> = BTreeMap::new();
        let mut len_subst: BTreeMap<String, ContractTerm> = BTreeMap::new();
        let mut temp_env = ctx.env.clone();

        for (idx, arg) in args.iter().enumerate() {
            let param_opt = callee.params.get(idx);
            if let Some(param) = param_opt {
                let expected_mode = match param.mode {
                    ParamMode::Let => ArgMode::Let,
                    ParamMode::Inout => ArgMode::Inout,
                    ParamMode::Sink => ArgMode::Sink,
                };
                if arg.mode != expected_mode {
                    self.diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E1007CallSignatureMismatch,
                            arg.span.clone(),
                            format!(
                                "parameter `{}` of `{callee_name}` expects `{}` mode, found `{}`",
                                param.name,
                                expected_mode.as_str(),
                                arg.mode.as_str()
                            ),
                            "Call-site argument passing mode must match the callee's parameter mode.",
                        )
                        .with_suggestion(format!(
                            "pass this argument using `{}` mode",
                            expected_mode.as_str()
                        )),
                    );
                }
            }

            let arg_res = match arg.mode {
                ArgMode::Let => {
                    if let Expr::Place(p) = &arg.expr
                        && p.fields.is_empty()
                        && let Some(info) = ctx.vars.get_mut(&p.root)
                    {
                        info.unhandled_err = None;
                    }
                    self.check_expr(&arg.expr, ctx)
                }
                ArgMode::Inout => {
                    if let Some(place) = extract_place(&arg.expr) {
                        let ty = self.check_place_inout(place, &arg.span, ctx);
                        let interval = if place.fields.is_empty() {
                            ctx.env.get_interval(&place.root)
                        } else {
                            default_interval_for_type(&ty)
                        };
                        ExprResult::with_interval(ty, interval)
                    } else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1008ImmutableMutation,
                                arg.span.clone(),
                                "`inout` argument must be a mutable place expression",
                                "Temporary rvalues cannot be borrowed `inout`.",
                            )
                            .with_suggestion("bind the value to a `var` variable first"),
                        );
                        self.check_expr(&arg.expr, ctx)
                    }
                }
                ArgMode::Sink => {
                    if let Some(place) = extract_place(&arg.expr) {
                        self.check_place_sink(place, &arg.span, ctx)
                    } else {
                        self.check_expr(&arg.expr, ctx)
                    }
                }
            };

            let param_is_sink = param_opt.is_some_and(|p| p.mode == ParamMode::Sink);
            let is_thread_transfer =
                is_thread_transfer_primitive(callee_name) || has_spawn_capability(&callee.using);
            if is_thread_transfer
                && !is_spawn_fn_ptr_arg(callee_name, idx, args.len(), param_opt, &arg_res.ty)
            {
                self.check_thread_transfer_arg(callee_name, arg, &arg_res.ty, param_is_sink, ctx);
            } else if param_is_sink
                && arg.mode != ArgMode::Sink
                && !matches!(arg.expr, Expr::Sink { .. })
                && let Some(place) = extract_place(&arg.expr)
            {
                self.mark_place_moved_after_transfer(place, &arg.span, ctx);
            }

            if let Some(param) = param_opt {
                if !expr_compatible_with_type(&param.ty, &arg_res) {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        arg.span.clone(),
                        format!(
                            "argument `{}` to `{callee_name}` expects `{}`, found `{}`",
                            param.name, param.ty, arg_res.ty
                        ),
                        "Argument type does not match parameter type.",
                    ));
                }

                // Populate substitution terms for `where` contract evaluation.
                match &arg.expr {
                    Expr::Lit {
                        lit: Literal::I32(v),
                        ..
                    } => {
                        var_subst.insert(param.name.clone(), ContractTerm::Int(*v as i128));
                    }
                    Expr::Lit {
                        lit: Literal::I64(v),
                        ..
                    } => {
                        var_subst.insert(param.name.clone(), ContractTerm::Int(*v as i128));
                    }
                    Expr::Lit {
                        lit: Literal::Usize(v),
                        ..
                    } => {
                        var_subst.insert(param.name.clone(), ContractTerm::Int(*v as i128));
                    }
                    Expr::Place(p) if p.fields.is_empty() => {
                        var_subst.insert(param.name.clone(), ContractTerm::Var(p.root.clone()));
                        len_subst.insert(param.name.clone(), ContractTerm::Len(p.root.clone()));
                    }
                    _ => {
                        let tmp = format!("__arg_{}", ctx.temp_counter);
                        ctx.temp_counter += 1;
                        temp_env.set_interval(tmp.clone(), arg_res.interval);
                        var_subst.insert(param.name.clone(), ContractTerm::Var(tmp));
                    }
                }
            }
        }

        // 5. Evaluate callee `where` contracts against call-site abstract state.
        for (clause_idx, clause) in callee.where_clauses.iter().enumerate() {
            let inst_pred = substitute_predicate(&clause.predicate, &var_subst, &len_subst);
            let (verdict, detail) = temp_env.eval_predicate(&inst_pred);
            let pred_str = inst_pred.to_string();
            let is_static = self
                .static_contract_clauses
                .contains(&(callee_name.to_string(), clause_idx));

            self.contracts.push(ContractRecord {
                context: format!("call `{callee_name}` from `{}`", ctx.func.name),
                predicate: pred_str.clone(),
                span: span.clone(),
                verdict,
                detail: detail.clone(),
            });

            if verdict == ContractVerdict::StaticallyViolated {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E3004ContractViolated,
                        span.clone(),
                        format!(
                            "`where` contract `{}` violated in call to `{callee_name}` (instantiated: `{pred_str}`)",
                            clause.predicate
                        ),
                        format!("Static constant/interval analysis proved this contract always fails ({detail})."),
                    )
                    .with_related(
                        clause.span.clone(),
                        format!("contract declared on `{callee_name}` here"),
                    )
                    .with_suggestion("pass arguments that satisfy the `where` bound or guard with an `if` check"),
                );
            } else if is_static && verdict == ContractVerdict::RuntimeTrapRequired {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E3007StaticContractUnproven,
                        span.clone(),
                        format!(
                            "`where static` contract `{}` on `{callee_name}` could not be statically proven (instantiated: `{pred_str}`)",
                            clause.predicate
                        ),
                        format!("`static requires` forbids falling back to a runtime check ({detail})."),
                    )
                    .with_related(
                        clause.span.clone(),
                        format!("static contract declared on `{callee_name}` here"),
                    )
                    .with_suggestion("narrow the argument with an `if` guard or a caller `where` precondition so the interval checker can prove it statically"),
                );
            }
        }

        // Invalidate refined intervals for any `inout` arguments since callee may mutate them.
        for arg in args {
            if arg.mode == ArgMode::Inout
                && let Some(place) = extract_place(&arg.expr)
                && place.fields.is_empty()
                && let Some(info) = ctx.vars.get(&place.root)
                && info.ty.is_int()
            {
                ctx.env
                    .set_interval(place.root.clone(), default_interval_for_type(&info.ty));
            }
        }

        ExprResult::new(callee.ret_ty.clone())
    }

    fn check_place_read(&mut self, place: &Place, ctx: &mut FnContext<'a>) -> ExprResult {
        let Some(info) = ctx.vars.get(&place.root).cloned() else {
            if place.fields.is_empty()
                && let Some(fdef) = self.functions.get(&place.root)
            {
                return ExprResult::new(Type::FnPtr {
                    params: fdef.params.iter().map(|p| (p.mode, p.ty.clone())).collect(),
                    ret_ty: Box::new(fdef.ret_ty.clone()),
                });
            }
            self.diagnostics.push(Diagnostic::error(
                DiagnosticCode::E1005UndefinedSymbol,
                place.span.clone(),
                format!("undefined variable `{}`", place.root),
                "Variable is not declared in the current scope.",
            ));
            return ExprResult::new(Type::Never);
        };

        if let OwnershipState::Moved { moved_at } = &info.ownership {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1002UseAfterMove,
                    place.span.clone(),
                    format!("use of moved value `{}`", place.display_path()),
                    format!(
                        "`{}` was moved (consumed by `sink` or move-only transfer) and is no longer valid.",
                        place.root
                    ),
                )
                .with_related(moved_at.clone(), format!("`{}` was moved here", place.root))
                .with_suggestion(format!(
                    "avoid using `{}` after `sink`, or pass it as `let`/`inout` instead",
                    place.root
                )),
            );
        }

        let Some(ty) = self.resolve_place_type(&info.ty, &place.fields, &place.span) else {
            return ExprResult::new(Type::Never);
        };

        let interval = if place.fields.is_empty() && ty.is_int() {
            ctx.env.get_interval(&place.root)
        } else {
            default_interval_for_type(&ty)
        };
        ExprResult::with_interval(ty, interval)
    }

    fn check_place_sink(
        &mut self,
        place: &Place,
        span: &Span,
        ctx: &mut FnContext<'a>,
    ) -> ExprResult {
        let Some(info) = ctx.vars.get(&place.root).cloned() else {
            self.diagnostics.push(Diagnostic::error(
                DiagnosticCode::E1005UndefinedSymbol,
                place.span.clone(),
                format!("undefined variable `{}`", place.root),
                "Cannot `sink` an undeclared variable.",
            ));
            return ExprResult::new(Type::Never);
        };

        if info.is_inout_param {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1004InoutEscape,
                    span.clone(),
                    format!("cannot `sink` `inout` parameter `{}`", place.root),
                    "`inout` parameters are borrowed from the caller and cannot be consumed/moved out.",
                )
                .with_suggestion("pass by `inout` or `let`, or change the parameter to `sink`"),
            );
        }

        if let OwnershipState::Moved { moved_at } = &info.ownership {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1002UseAfterMove,
                    span.clone(),
                    format!("use of moved value `{}` in `sink`", place.display_path()),
                    format!("`{}` was already moved by an earlier `sink`.", place.root),
                )
                .with_related(
                    moved_at.clone(),
                    format!("`{}` was previously moved here", place.root),
                )
                .with_suggestion("remove the duplicate `sink` or re-initialize the variable first"),
            );
        }

        let ty = self
            .resolve_place_type(&info.ty, &place.fields, &place.span)
            .unwrap_or(Type::Never);
        let interval = if place.fields.is_empty() && ty.is_int() {
            ctx.env.get_interval(&place.root)
        } else {
            default_interval_for_type(&ty)
        };

        if let Some(var_mut) = ctx.vars.get_mut(&place.root) {
            var_mut.ownership = OwnershipState::Moved {
                moved_at: span.clone(),
            };
            var_mut.unhandled_err = None;
        }

        ExprResult::with_interval(ty, interval)
    }

    fn check_place_inout(&mut self, place: &Place, span: &Span, ctx: &mut FnContext<'a>) -> Type {
        let Some(info) = ctx.vars.get(&place.root).cloned() else {
            self.diagnostics.push(Diagnostic::error(
                DiagnosticCode::E1005UndefinedSymbol,
                place.span.clone(),
                format!("undefined variable `{}`", place.root),
                "Cannot borrow an undeclared variable `inout`.",
            ));
            return Type::Never;
        };

        if !info.mutable {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1008ImmutableMutation,
                    span.clone(),
                    format!(
                        "cannot pass immutable binding `{}` as `inout`",
                        place.display_path()
                    ),
                    "`inout` requires a mutable binding (`var`) or an `inout` parameter.",
                )
                .with_suggestion(format!("declare `{}` as `var {}`", place.root, place.root)),
            );
        }

        if let OwnershipState::Moved { moved_at } = &info.ownership {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E1002UseAfterMove,
                    span.clone(),
                    format!(
                        "cannot borrow moved value `{}` as `inout`",
                        place.display_path()
                    ),
                    format!("`{}` was previously consumed by `sink`.", place.root),
                )
                .with_related(moved_at.clone(), format!("`{}` was moved here", place.root))
                .with_suggestion(format!(
                    "re-initialize `{}` before borrowing `inout`",
                    place.root
                )),
            );
        }

        self.resolve_place_type(&info.ty, &place.fields, &place.span)
            .unwrap_or(Type::Never)
    }

    fn resolve_place_type(
        &mut self,
        root_ty: &Type,
        fields: &[String],
        span: &Span,
    ) -> Option<Type> {
        let mut current = root_ty.clone();
        for fname in fields {
            match current {
                Type::Struct(ref sname) => {
                    let Some(sdef) = self.structs.get(sname) else {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            span.clone(),
                            format!("undefined struct `{sname}`"),
                            "Cannot project field from an unknown struct.",
                        ));
                        return None;
                    };
                    if let Some(fdef) = sdef.fields.iter().find(|f| &f.name == fname) {
                        current = fdef.ty.clone();
                    } else {
                        self.diagnostics.push(Diagnostic::error(
                            DiagnosticCode::E1005UndefinedSymbol,
                            span.clone(),
                            format!("struct `{sname}` has no field `{fname}`"),
                            "Field projection refers to a non-existent struct field.",
                        ));
                        return None;
                    }
                }
                other => {
                    self.diagnostics.push(Diagnostic::error(
                        DiagnosticCode::E1006TypeMismatch,
                        span.clone(),
                        format!("cannot access field `{fname}` on non-struct type `{other}`"),
                        "Field projection is only valid on struct types.",
                    ));
                    return None;
                }
            }
        }
        Some(current)
    }
}

struct FnContext<'a> {
    func: &'a FnDef,
    vars: BTreeMap<String, VarInfo>,
    env: AbstractEnv,
    temp_counter: usize,
    loop_depth: usize,
    raw_mem_depth: usize,
}

fn types_compatible(expected: &Type, actual: &Type) -> bool {
    if expected == actual || *actual == Type::Never || *expected == Type::Never {
        return true;
    }
    match (expected, actual) {
        (
            Type::UninitBuf {
                elem: e1,
                len: None,
            },
            Type::UninitBuf { elem: e2, .. },
        ) => types_compatible(e1, e2),
        (Type::Slice(a), Type::Slice(b)) => types_compatible(a, b),
        (Type::Slice(a), Type::Array { elem: b, .. }) => types_compatible(a, b),
        (Type::Array { elem: e1, len: l1 }, Type::Array { elem: e2, len: l2 }) => {
            l1 == l2 && types_compatible(e1, e2)
        }
        (Type::Fallible { ok: o1, err: e1 }, Type::Fallible { ok: o2, err: e2 }) => {
            types_compatible(o1, o2) && types_compatible(e1, e2)
        }
        (
            Type::BorrowedRef {
                mutable: false,
                inner,
            },
            Type::Str,
        ) if inner.is_int() || **inner == Type::Unit => true,
        (
            Type::RawPtr {
                mutable: false,
                inner,
            },
            Type::Str,
        ) if inner.is_int() || **inner == Type::Unit => true,
        (
            Type::RawPtr {
                mutable: m1,
                inner: i1,
            },
            Type::RawPtr {
                mutable: m2,
                inner: i2,
            },
        ) => m1 == m2 && types_compatible(i1, i2),
        (
            Type::FnPtr {
                params: p1,
                ret_ty: r1,
            },
            Type::FnPtr {
                params: p2,
                ret_ty: r2,
            },
        ) => {
            p1.len() == p2.len()
                && p1
                    .iter()
                    .zip(p2.iter())
                    .all(|((m1, t1), (m2, t2))| m1 == m2 && types_compatible(t1, t2))
                && types_compatible(r1, r2)
        }
        _ => false,
    }
}

fn expr_compatible_with_type(expected: &Type, actual: &ExprResult) -> bool {
    if types_compatible(expected, &actual.ty) {
        return true;
    }
    if let (
        Type::Array {
            elem: exp_elem,
            len: exp_len,
        },
        Type::Slice(act_elem),
        Some(lit_len),
    ) = (expected, &actual.ty, actual.fresh_slice_len)
    {
        return *exp_len == lit_len && types_compatible(exp_elem, act_elem);
    }
    false
}

fn extract_root_place(expr: &Expr) -> Option<&Place> {
    match expr {
        Expr::Place(p) => Some(p),
        Expr::Index { target, .. } => extract_root_place(target),
        _ => None,
    }
}

fn extract_place(expr: &Expr) -> Option<&Place> {
    match expr {
        Expr::Place(p) | Expr::Sink { place: p, .. } | Expr::BorrowInout { place: p, .. } => {
            Some(p)
        }
        _ => None,
    }
}

fn expr_to_term(expr: &Expr) -> Option<ContractTerm> {
    match expr {
        Expr::Lit {
            lit: Literal::I32(v),
            ..
        } => Some(ContractTerm::Int(*v as i128)),
        Expr::Lit {
            lit: Literal::I64(v),
            ..
        } => Some(ContractTerm::Int(*v as i128)),
        Expr::Lit {
            lit: Literal::Usize(v),
            ..
        } => Some(ContractTerm::Int(*v as i128)),
        Expr::Place(p) if p.fields.is_empty() => Some(ContractTerm::Var(p.root.clone())),
        Expr::Binary {
            op: BinOp::Add,
            lhs,
            rhs,
            ..
        } => Some(ContractTerm::Add(
            Box::new(expr_to_term(lhs)?),
            Box::new(expr_to_term(rhs)?),
        )),
        Expr::Binary {
            op: BinOp::Sub,
            lhs,
            rhs,
            ..
        } => Some(ContractTerm::Sub(
            Box::new(expr_to_term(lhs)?),
            Box::new(expr_to_term(rhs)?),
        )),
        Expr::SliceLen { target, .. } => match target.as_ref() {
            Expr::Place(p) if p.fields.is_empty() => Some(ContractTerm::Len(p.root.clone())),
            _ => None,
        },
        _ => None,
    }
}

fn collect_mutated_vars(stmts: &[Stmt], out: &mut BTreeSet<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { value, .. } => collect_mutated_vars_expr(value, out),
            Stmt::Assign { place, value, .. } => {
                out.insert(place.root.clone());
                collect_mutated_vars_expr(value, out);
            }
            Stmt::IndexAssign {
                target,
                index,
                value,
                ..
            } => {
                if let Some(root_place) = extract_root_place(target) {
                    out.insert(root_place.root.clone());
                }
                collect_mutated_vars_expr(target, out);
                collect_mutated_vars_expr(index, out);
                collect_mutated_vars_expr(value, out);
            }
            Stmt::Expr { expr, .. } => collect_mutated_vars_expr(expr, out),
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                collect_mutated_vars_expr(cond, out);
                collect_mutated_vars(then_branch, out);
                collect_mutated_vars(else_branch, out);
            }
            Stmt::While { cond, body, .. } => {
                collect_mutated_vars_expr(cond, out);
                collect_mutated_vars(body, out);
            }
            Stmt::BoundedLoop {
                max_iters, body, ..
            } => {
                if let Some(m) = max_iters {
                    collect_mutated_vars_expr(m, out);
                }
                collect_mutated_vars(body, out);
            }
            Stmt::ForRange {
                start, end, body, ..
            } => {
                collect_mutated_vars_expr(start, out);
                collect_mutated_vars_expr(end, out);
                collect_mutated_vars(body, out);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    collect_mutated_vars_expr(expr, out);
                }
            }
            Stmt::Yield { value, .. } => {
                collect_mutated_vars_expr(value, out);
            }
            Stmt::RawBlock { body, .. } => {
                collect_mutated_vars(body, out);
            }
            Stmt::Parallel { branches, .. } => {
                for branch in branches {
                    collect_mutated_vars(branch, out);
                }
            }
            Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::WhereCheck { .. } => {}
        }
    }
}

fn stmts_contain_break(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Break { .. } => true,
        Stmt::RawBlock { body, .. } => stmts_contain_break(body),
        Stmt::Parallel { .. } => false,
        Stmt::If {
            then_branch,
            else_branch,
            ..
        } => stmts_contain_break(then_branch) || stmts_contain_break(else_branch),
        _ => false,
    })
}

fn block_always_terminates(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_always_terminates)
}

fn stmt_always_terminates(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Return { .. } | Stmt::Break { .. } | Stmt::Continue { .. } => true,
        Stmt::If {
            then_branch,
            else_branch,
            ..
        } => {
            !else_branch.is_empty()
                && block_always_terminates(then_branch)
                && block_always_terminates(else_branch)
        }
        Stmt::RawBlock { body, .. } => block_always_terminates(body),
        Stmt::Expr { expr, .. } => expr_always_terminates(expr),
        Stmt::Let { .. }
        | Stmt::Assign { .. }
        | Stmt::IndexAssign { .. }
        | Stmt::Yield { .. }
        | Stmt::While { .. }
        | Stmt::BoundedLoop { .. }
        | Stmt::ForRange { .. }
        | Stmt::Parallel { .. }
        | Stmt::WhereCheck { .. } => false,
    }
}

fn expr_always_terminates(expr: &Expr) -> bool {
    match expr {
        Expr::Fail { .. } => true,
        Expr::Block { stmts, tail, .. } => {
            block_always_terminates(stmts) || tail.as_deref().is_some_and(expr_always_terminates)
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => else_branch
            .as_deref()
            .is_some_and(|e| expr_always_terminates(then_branch) && expr_always_terminates(e)),
        Expr::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|a| expr_always_terminates(&a.body))
        }
        Expr::Catch { expr, fallback, .. } => {
            expr_always_terminates(expr) && expr_always_terminates(fallback)
        }
        _ => false,
    }
}

fn collect_mutated_vars_expr(expr: &Expr, out: &mut BTreeSet<String>) {
    match expr {
        Expr::Call { args, .. } => {
            for arg in args {
                if arg.mode == ArgMode::Inout
                    && let Some(place) = extract_place(&arg.expr)
                {
                    out.insert(place.root.clone());
                }
                collect_mutated_vars_expr(&arg.expr, out);
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_mutated_vars_expr(lhs, out);
            collect_mutated_vars_expr(rhs, out);
        }
        Expr::Unary { operand, .. } => collect_mutated_vars_expr(operand, out),
        Expr::StructInit { fields, .. } => {
            for (_, fexpr) in fields {
                collect_mutated_vars_expr(fexpr, out);
            }
        }
        Expr::Try { expr, .. } | Expr::OkVal { expr, .. } | Expr::ErrVal { expr, .. } => {
            collect_mutated_vars_expr(expr, out);
        }
        Expr::Catch { expr, fallback, .. } => {
            collect_mutated_vars_expr(expr, out);
            collect_mutated_vars_expr(fallback, out);
        }
        Expr::BufWrite { index, value, .. } => {
            collect_mutated_vars_expr(index, out);
            collect_mutated_vars_expr(value, out);
        }
        Expr::BufFill { value, .. } => collect_mutated_vars_expr(value, out),
        Expr::BufRead { index, .. } => collect_mutated_vars_expr(index, out),
        Expr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_mutated_vars_expr(elem, out);
            }
        }
        Expr::Index { target, index, .. } => {
            collect_mutated_vars_expr(target, out);
            collect_mutated_vars_expr(index, out);
        }
        Expr::SliceLen { target, .. } => collect_mutated_vars_expr(target, out),
        Expr::EnumConstruct { payload, .. } => {
            for p in payload {
                collect_mutated_vars_expr(p, out);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_mutated_vars_expr(scrutinee, out);
            for arm in arms {
                collect_mutated_vars_expr(&arm.body, out);
            }
        }
        Expr::Block { stmts, tail, .. } => {
            collect_mutated_vars(stmts, out);
            if let Some(t) = tail {
                collect_mutated_vars_expr(t, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_mutated_vars_expr(cond, out);
            collect_mutated_vars_expr(then_branch, out);
            if let Some(e) = else_branch {
                collect_mutated_vars_expr(e, out);
            }
        }
        Expr::Fail { expr, .. } | Expr::Cast { expr, .. } => {
            collect_mutated_vars_expr(expr, out);
        }
        Expr::RawBlock { stmts, tail, .. } => {
            collect_mutated_vars(stmts, out);
            if let Some(t) = tail {
                collect_mutated_vars_expr(t, out);
            }
        }
        Expr::MemIntrinsic { kind, .. } => match kind {
            MemIntrinsicKind::PtrOf { expr }
            | MemIntrinsicKind::IntToPtr { addr: expr, .. }
            | MemIntrinsicKind::PtrToInt { ptr: expr }
            | MemIntrinsicKind::VolatileRead { ptr: expr, .. } => {
                collect_mutated_vars_expr(expr, out);
            }
            MemIntrinsicKind::PtrMut { expr, .. } => {
                if let Some(place) = extract_place(expr) {
                    out.insert(place.root.clone());
                }
                collect_mutated_vars_expr(expr, out);
            }
            MemIntrinsicKind::VolatileWrite { ptr, value, .. } => {
                collect_mutated_vars_expr(ptr, out);
                collect_mutated_vars_expr(value, out);
            }
        },
        Expr::ArithIntrinsic { kind, args, .. } => {
            if kind.is_checked()
                && let Some(out_arg) = args.get(2)
                && let Some(place) = extract_place(out_arg)
            {
                out.insert(place.root.clone());
            }
            for arg in args {
                collect_mutated_vars_expr(arg, out);
            }
        }
        Expr::BitfieldIntrinsic { args, .. } => {
            for arg in args {
                collect_mutated_vars_expr(arg, out);
            }
        }
        Expr::MmioIntrinsic { kind, .. } => match kind {
            MmioIntrinsicKind::Bind { addr, .. } => collect_mutated_vars_expr(addr, out),
            MmioIntrinsicKind::Read { reg_expr, .. } => collect_mutated_vars_expr(reg_expr, out),
            MmioIntrinsicKind::Write {
                reg_expr, value, ..
            } => {
                collect_mutated_vars_expr(reg_expr, out);
                collect_mutated_vars_expr(value, out);
            }
        },
        Expr::Lit { .. }
        | Expr::Place(_)
        | Expr::Sink { .. }
        | Expr::BorrowInout { .. }
        | Expr::UninitBufNew { .. }
        | Expr::BufFreeze { .. } => {}
    }
}

fn expr_to_predicate(expr: &Expr) -> Option<Predicate> {
    match expr {
        Expr::Binary { op, lhs, rhs, .. } => match op {
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let cmp = match op {
                    BinOp::Eq => CmpOp::Eq,
                    BinOp::Ne => CmpOp::Ne,
                    BinOp::Lt => CmpOp::Lt,
                    BinOp::Le => CmpOp::Le,
                    BinOp::Gt => CmpOp::Gt,
                    BinOp::Ge => CmpOp::Ge,
                    _ => unreachable!(),
                };
                Some(Predicate::Cmp {
                    op: cmp,
                    lhs: expr_to_term(lhs)?,
                    rhs: expr_to_term(rhs)?,
                })
            }
            BinOp::And => Some(Predicate::And(
                Box::new(expr_to_predicate(lhs)?),
                Box::new(expr_to_predicate(rhs)?),
            )),
            BinOp::Or => Some(Predicate::Or(
                Box::new(expr_to_predicate(lhs)?),
                Box::new(expr_to_predicate(rhs)?),
            )),
            _ => None,
        },
        Expr::Unary {
            op: UnOp::Not,
            operand,
            ..
        } => {
            let inner = expr_to_predicate(operand)?;
            negate_predicate(&inner)
        }
        _ => None,
    }
}

fn negate_predicate(pred: &Predicate) -> Option<Predicate> {
    match pred {
        Predicate::Cmp { op, lhs, rhs } => Some(Predicate::Cmp {
            op: op.negate(),
            lhs: lhs.clone(),
            rhs: rhs.clone(),
        }),
        Predicate::And(a, b) => Some(Predicate::Or(
            Box::new(negate_predicate(a)?),
            Box::new(negate_predicate(b)?),
        )),
        Predicate::Or(a, b) => Some(Predicate::And(
            Box::new(negate_predicate(a)?),
            Box::new(negate_predicate(b)?),
        )),
    }
}

fn assume_predicate_refined(env: &mut AbstractEnv, pred: &Predicate) {
    env.assume_predicate(pred);
    refine_ne_boundaries(env, pred);
}

fn refine_ne_boundaries(env: &mut AbstractEnv, pred: &Predicate) {
    match pred {
        Predicate::And(a, b) => {
            refine_ne_boundaries(env, a);
            refine_ne_boundaries(env, b);
        }
        Predicate::Or(_, _) => {}
        Predicate::Cmp {
            op: CmpOp::Ne,
            lhs,
            rhs,
        } => {
            let refine_side =
                |env: &mut AbstractEnv, var_term: &ContractTerm, val_term: &ContractTerm| {
                    let key = match var_term {
                        ContractTerm::Var(v) => v.clone(),
                        ContractTerm::Len(v) => format!("{v}.len"),
                        _ => return,
                    };
                    let Some(c) = env.eval_term(val_term).as_const() else {
                        return;
                    };
                    let cur = env.get_interval(&key);
                    if cur.min == Some(c) && cur.max.is_none_or(|hi| c < hi) {
                        env.refine_interval(
                            key,
                            Interval {
                                min: Some(c.saturating_add(1)),
                                max: None,
                            },
                        );
                    } else if cur.max == Some(c) && cur.min.is_none_or(|lo| lo < c) {
                        env.refine_interval(
                            key,
                            Interval {
                                min: None,
                                max: Some(c.saturating_sub(1)),
                            },
                        );
                    }
                };
            refine_side(env, lhs, rhs);
            refine_side(env, rhs, lhs);
        }
        Predicate::Cmp { .. } => {}
    }
}

fn is_ffi_capability(cap: &Capability) -> bool {
    matches!(cap, Capability::Ffi)
        || matches!(cap, Capability::Custom(name) if name.eq_ignore_ascii_case("ffi"))
}

fn has_ffi_capability(using: &[Capability]) -> bool {
    using.iter().any(is_ffi_capability)
}

fn is_mem_capability(cap: &Capability) -> bool {
    matches!(cap, Capability::Mem)
        || matches!(cap, Capability::Custom(name) if name.eq_ignore_ascii_case("mem"))
}

fn has_mem_capability(using: &[Capability]) -> bool {
    using.iter().any(is_mem_capability)
}

fn is_asm_capability(cap: &Capability) -> bool {
    matches!(cap, Capability::Asm)
        || matches!(cap, Capability::Custom(name) if name.eq_ignore_ascii_case("asm"))
}

fn has_asm_capability(using: &[Capability]) -> bool {
    using.iter().any(is_asm_capability)
}

fn is_spawn_capability(cap: &Capability) -> bool {
    matches!(cap, Capability::Spawn)
        || matches!(cap, Capability::Custom(name) if name.eq_ignore_ascii_case("spawn"))
}

fn has_spawn_capability(using: &[Capability]) -> bool {
    using.iter().any(is_spawn_capability)
}

fn is_thread_spawn_callee(name: &str) -> bool {
    name == "spawn"
        || name == "parallel"
        || name == "scoped_spawn"
        || name.starts_with("fmx_thread_spawn")
        || name.starts_with("thread_spawn")
        || name.starts_with("spawn_")
        || name.starts_with("scoped_spawn_")
        || name.starts_with("parallel_spawn")
}

fn is_thread_transfer_primitive(name: &str) -> bool {
    name == "spawn"
        || name == "scoped_spawn"
        || name.starts_with("fmx_thread_spawn")
        || name.starts_with("thread_spawn")
        || name.starts_with("spawn_")
        || name.starts_with("scoped_spawn_")
        || name.starts_with("fmx_chan_send")
        || name.starts_with("chan_send")
        || name.starts_with("channel_send")
        || name.starts_with("parallel_spawn")
}

fn is_spawn_fn_ptr_arg(
    callee_name: &str,
    arg_idx: usize,
    total_args: usize,
    param_opt: Option<&crate::hir::Param>,
    arg_ty: &Type,
) -> bool {
    if arg_idx != 0 || total_args < 2 || !is_thread_spawn_callee(callee_name) {
        return false;
    }
    if let Some(param) = param_opt {
        let pname = param.name.as_str();
        if matches!(
            pname,
            "fn_ptr" | "func" | "entry" | "worker" | "callback" | "start_routine" | "f"
        ) || pname.ends_with("_fn")
            || pname.starts_with("fn_")
        {
            return true;
        }
    }
    matches!(
        arg_ty,
        Type::RawPtr { mutable: false, .. } | Type::FnPtr { .. }
    )
}

fn is_non_send_guard_type(name: &str) -> bool {
    name == "MutexGuard"
        || name.starts_with("MutexGuard")
        || name == "RwLockReadGuard"
        || name.starts_with("RwLockReadGuard")
        || name == "RwLockWriteGuard"
        || name.starts_with("RwLockWriteGuard")
}

fn is_audited_sync_send_type(name: &str) -> bool {
    if is_non_send_guard_type(name) {
        return false;
    }
    matches!(name, "AtomicI64" | "MutexI64" | "ChannelI64" | "JoinHandle")
        || name.starts_with("Atomic[")
        || name.starts_with("Mutex[")
        || name.starts_with("Channel[")
        || name.starts_with("JoinHandle[")
        || name.starts_with("Atomic<")
        || name.starts_with("Mutex<")
        || name.starts_with("Channel<")
        || name.starts_with("JoinHandle<")
}

fn is_known_non_send_container(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "SafeString"
            | "VecI64"
            | "FermixStr"
            | "FermixVecI64"
            | "FermixHashMapI64"
            | "FermixArena"
            | "FermixUninitBuf"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParallelAccessKind {
    Read,
    Write,
    Inout,
    Sink,
}

impl ParallelAccessKind {
    fn is_exclusive(self) -> bool {
        !matches!(self, ParallelAccessKind::Read)
    }

    fn as_str(self) -> &'static str {
        match self {
            ParallelAccessKind::Read => "read",
            ParallelAccessKind::Write => "write",
            ParallelAccessKind::Inout => "`inout` borrow",
            ParallelAccessKind::Sink => "`sink` move",
        }
    }
}

#[derive(Debug, Clone)]
struct ParallelAccess {
    place: Place,
    span: Span,
    kind: ParallelAccessKind,
}

fn collect_parallel_accesses_stmts(
    stmts: &[Stmt],
    outer_vars: &BTreeSet<String>,
    shadowed: &mut BTreeSet<String>,
    out: &mut Vec<ParallelAccess>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
                shadowed.insert(name.clone());
            }
            Stmt::Assign { place, value, span } => {
                collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
                if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                    out.push(ParallelAccess {
                        place: place.clone(),
                        span: span.clone(),
                        kind: ParallelAccessKind::Write,
                    });
                }
            }
            Stmt::IndexAssign {
                target,
                index,
                value,
                span,
            } => {
                if let Some(root_place) = extract_root_place(target)
                    && outer_vars.contains(&root_place.root)
                    && !shadowed.contains(&root_place.root)
                {
                    out.push(ParallelAccess {
                        place: root_place.clone(),
                        span: span.clone(),
                        kind: ParallelAccessKind::Write,
                    });
                }
                collect_parallel_accesses_expr(index, outer_vars, shadowed, out);
                collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
            }
            Stmt::Expr { expr, .. } => {
                collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                collect_parallel_accesses_expr(cond, outer_vars, shadowed, out);
                let mut then_shadow = shadowed.clone();
                collect_parallel_accesses_stmts(then_branch, outer_vars, &mut then_shadow, out);
                let mut else_shadow = shadowed.clone();
                collect_parallel_accesses_stmts(else_branch, outer_vars, &mut else_shadow, out);
            }
            Stmt::While { cond, body, .. } => {
                collect_parallel_accesses_expr(cond, outer_vars, shadowed, out);
                let mut body_shadow = shadowed.clone();
                collect_parallel_accesses_stmts(body, outer_vars, &mut body_shadow, out);
            }
            Stmt::BoundedLoop {
                max_iters, body, ..
            } => {
                if let Some(m) = max_iters {
                    collect_parallel_accesses_expr(m, outer_vars, shadowed, out);
                }
                let mut body_shadow = shadowed.clone();
                collect_parallel_accesses_stmts(body, outer_vars, &mut body_shadow, out);
            }
            Stmt::ForRange {
                var,
                start,
                end,
                body,
                ..
            } => {
                collect_parallel_accesses_expr(start, outer_vars, shadowed, out);
                collect_parallel_accesses_expr(end, outer_vars, shadowed, out);
                let mut body_shadow = shadowed.clone();
                body_shadow.insert(var.clone());
                collect_parallel_accesses_stmts(body, outer_vars, &mut body_shadow, out);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
                }
            }
            Stmt::Yield {
                is_inout,
                value,
                span,
            } => {
                if *is_inout
                    && let Some(place) = extract_place(value)
                    && outer_vars.contains(&place.root)
                    && !shadowed.contains(&place.root)
                {
                    out.push(ParallelAccess {
                        place: place.clone(),
                        span: span.clone(),
                        kind: ParallelAccessKind::Inout,
                    });
                } else {
                    collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
                }
            }
            Stmt::RawBlock { body, .. } => {
                let mut inner_shadow = shadowed.clone();
                collect_parallel_accesses_stmts(body, outer_vars, &mut inner_shadow, out);
            }
            Stmt::Parallel { branches, .. } => {
                for branch in branches {
                    let mut inner_shadow = shadowed.clone();
                    collect_parallel_accesses_stmts(branch, outer_vars, &mut inner_shadow, out);
                }
            }
            Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::WhereCheck { .. } => {}
        }
    }
}

fn collect_parallel_accesses_expr(
    expr: &Expr,
    outer_vars: &BTreeSet<String>,
    shadowed: &BTreeSet<String>,
    out: &mut Vec<ParallelAccess>,
) {
    match expr {
        Expr::Place(place) => {
            if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                out.push(ParallelAccess {
                    place: place.clone(),
                    span: place.span.clone(),
                    kind: ParallelAccessKind::Read,
                });
            }
        }
        Expr::Sink { place, span } => {
            if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                out.push(ParallelAccess {
                    place: place.clone(),
                    span: span.clone(),
                    kind: ParallelAccessKind::Sink,
                });
            }
        }
        Expr::BorrowInout { place, span } => {
            if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                out.push(ParallelAccess {
                    place: place.clone(),
                    span: span.clone(),
                    kind: ParallelAccessKind::Inout,
                });
            }
        }
        Expr::Call { args, .. } => {
            for arg in args {
                match arg.mode {
                    ArgMode::Inout => {
                        if let Some(place) = extract_place(&arg.expr) {
                            if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                                out.push(ParallelAccess {
                                    place: place.clone(),
                                    span: arg.span.clone(),
                                    kind: ParallelAccessKind::Inout,
                                });
                            }
                        } else {
                            collect_parallel_accesses_expr(&arg.expr, outer_vars, shadowed, out);
                        }
                    }
                    ArgMode::Sink => {
                        if let Some(place) = extract_place(&arg.expr) {
                            if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                                out.push(ParallelAccess {
                                    place: place.clone(),
                                    span: arg.span.clone(),
                                    kind: ParallelAccessKind::Sink,
                                });
                            }
                        } else {
                            collect_parallel_accesses_expr(&arg.expr, outer_vars, shadowed, out);
                        }
                    }
                    ArgMode::Let => {
                        collect_parallel_accesses_expr(&arg.expr, outer_vars, shadowed, out);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_parallel_accesses_expr(lhs, outer_vars, shadowed, out);
            collect_parallel_accesses_expr(rhs, outer_vars, shadowed, out);
        }
        Expr::Unary { operand, .. } => {
            collect_parallel_accesses_expr(operand, outer_vars, shadowed, out);
        }
        Expr::StructInit { fields, .. } => {
            for (_, fexpr) in fields {
                collect_parallel_accesses_expr(fexpr, outer_vars, shadowed, out);
            }
        }
        Expr::Try { expr, .. } | Expr::OkVal { expr, .. } | Expr::ErrVal { expr, .. } => {
            collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
        }
        Expr::Catch {
            expr,
            err_binding,
            fallback,
            ..
        } => {
            collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
            let mut fb_shadow = shadowed.clone();
            fb_shadow.insert(err_binding.clone());
            collect_parallel_accesses_expr(fallback, outer_vars, &fb_shadow, out);
        }
        Expr::BufWrite {
            target,
            index,
            value,
            span,
        } => {
            if outer_vars.contains(&target.root) && !shadowed.contains(&target.root) {
                out.push(ParallelAccess {
                    place: target.clone(),
                    span: span.clone(),
                    kind: ParallelAccessKind::Write,
                });
            }
            collect_parallel_accesses_expr(index, outer_vars, shadowed, out);
            collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
        }
        Expr::BufFill {
            target,
            value,
            span,
        } => {
            if outer_vars.contains(&target.root) && !shadowed.contains(&target.root) {
                out.push(ParallelAccess {
                    place: target.clone(),
                    span: span.clone(),
                    kind: ParallelAccessKind::Write,
                });
            }
            collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
        }
        Expr::BufFreeze { target, span } => {
            if outer_vars.contains(&target.root) && !shadowed.contains(&target.root) {
                out.push(ParallelAccess {
                    place: target.clone(),
                    span: span.clone(),
                    kind: ParallelAccessKind::Sink,
                });
            }
        }
        Expr::BufRead {
            target,
            index,
            span,
        } => {
            if outer_vars.contains(&target.root) && !shadowed.contains(&target.root) {
                out.push(ParallelAccess {
                    place: target.clone(),
                    span: span.clone(),
                    kind: ParallelAccessKind::Read,
                });
            }
            collect_parallel_accesses_expr(index, outer_vars, shadowed, out);
        }
        Expr::ArrayLit { elems, .. } => {
            for elem in elems {
                collect_parallel_accesses_expr(elem, outer_vars, shadowed, out);
            }
        }
        Expr::Index { target, index, .. } => {
            collect_parallel_accesses_expr(target, outer_vars, shadowed, out);
            collect_parallel_accesses_expr(index, outer_vars, shadowed, out);
        }
        Expr::SliceLen { target, .. } => {
            collect_parallel_accesses_expr(target, outer_vars, shadowed, out);
        }
        Expr::EnumConstruct { payload, .. } => {
            for p in payload {
                collect_parallel_accesses_expr(p, outer_vars, shadowed, out);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_parallel_accesses_expr(scrutinee, outer_vars, shadowed, out);
            for arm in arms {
                let mut arm_shadow = shadowed.clone();
                if let MatchPattern::Variant { bindings, .. } = &arm.pattern {
                    for b in bindings {
                        arm_shadow.insert(b.clone());
                    }
                }
                collect_parallel_accesses_expr(&arm.body, outer_vars, &arm_shadow, out);
            }
        }
        Expr::Block { stmts, tail, .. } => {
            let mut blk_shadow = shadowed.clone();
            collect_parallel_accesses_stmts(stmts, outer_vars, &mut blk_shadow, out);
            if let Some(t) = tail {
                collect_parallel_accesses_expr(t, outer_vars, &blk_shadow, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_parallel_accesses_expr(cond, outer_vars, shadowed, out);
            collect_parallel_accesses_expr(then_branch, outer_vars, shadowed, out);
            if let Some(e) = else_branch {
                collect_parallel_accesses_expr(e, outer_vars, shadowed, out);
            }
        }
        Expr::Fail { expr, .. } | Expr::Cast { expr, .. } => {
            collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
        }
        Expr::RawBlock { stmts, tail, .. } => {
            let mut inner_shadowed = shadowed.clone();
            collect_parallel_accesses_stmts(stmts, outer_vars, &mut inner_shadowed, out);
            if let Some(t) = tail {
                collect_parallel_accesses_expr(t, outer_vars, &inner_shadowed, out);
            }
        }
        Expr::MemIntrinsic { kind, span } => match kind {
            MemIntrinsicKind::PtrOf { expr }
            | MemIntrinsicKind::IntToPtr { addr: expr, .. }
            | MemIntrinsicKind::PtrToInt { ptr: expr }
            | MemIntrinsicKind::VolatileRead { ptr: expr, .. } => {
                collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
            }
            MemIntrinsicKind::PtrMut { expr, .. } => {
                if let Some(place) = extract_place(expr) {
                    if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                        out.push(ParallelAccess {
                            place: place.clone(),
                            span: span.clone(),
                            kind: ParallelAccessKind::Inout,
                        });
                    }
                } else {
                    collect_parallel_accesses_expr(expr, outer_vars, shadowed, out);
                }
            }
            MemIntrinsicKind::VolatileWrite { ptr, value, .. } => {
                collect_parallel_accesses_expr(ptr, outer_vars, shadowed, out);
                collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
            }
        },
        Expr::ArithIntrinsic {
            kind, args, span, ..
        } => {
            for (idx, arg) in args.iter().enumerate() {
                if kind.is_checked() && idx == 2 {
                    if let Some(place) = extract_place(arg) {
                        if outer_vars.contains(&place.root) && !shadowed.contains(&place.root) {
                            out.push(ParallelAccess {
                                place: place.clone(),
                                span: span.clone(),
                                kind: ParallelAccessKind::Inout,
                            });
                        }
                    } else {
                        collect_parallel_accesses_expr(arg, outer_vars, shadowed, out);
                    }
                } else {
                    collect_parallel_accesses_expr(arg, outer_vars, shadowed, out);
                }
            }
        }
        Expr::BitfieldIntrinsic { args, .. } => {
            for arg in args {
                collect_parallel_accesses_expr(arg, outer_vars, shadowed, out);
            }
        }
        Expr::MmioIntrinsic { kind, .. } => match kind {
            MmioIntrinsicKind::Bind { addr, .. } => {
                collect_parallel_accesses_expr(addr, outer_vars, shadowed, out);
            }
            MmioIntrinsicKind::Read { reg_expr, .. } => {
                collect_parallel_accesses_expr(reg_expr, outer_vars, shadowed, out);
            }
            MmioIntrinsicKind::Write {
                reg_expr, value, ..
            } => {
                collect_parallel_accesses_expr(reg_expr, outer_vars, shadowed, out);
                collect_parallel_accesses_expr(value, outer_vars, shadowed, out);
            }
        },
        Expr::Lit { .. } | Expr::UninitBufNew { .. } => {}
    }
}

impl<'a> Checker<'a> {
    fn check_thread_transfer_arg(
        &mut self,
        callee_name: &str,
        arg: &crate::hir::Arg,
        arg_ty: &Type,
        param_is_sink: bool,
        ctx: &mut FnContext<'a>,
    ) {
        if !self.is_type_send(arg_ty) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E5001NonSendThreadTransfer,
                    arg.span.clone(),
                    format!(
                        "cannot transfer non-`Send` type `{arg_ty}` across thread boundary in `{callee_name}`"
                    ),
                    "ADR-12 MVS auto-`Send` permits only pure value types and audited sync primitives (`Atomic*`, `Mutex*`, `Channel*`, `JoinHandle`) across threads; raw pointers, bare references, pointer-bearing containers, and scoped lock guards (`MutexGuard*`) are non-`Send`.",
                )
                .with_suggestion(
                    "pass an owned `Send` value or an audited sync primitive (`AtomicI64`, `MutexI64`, `ChannelI64`) instead",
                ),
            );
        }

        let already_sunk = arg.mode == ArgMode::Sink || matches!(arg.expr, Expr::Sink { .. });
        let is_shared_sync_borrow = arg.mode == ArgMode::Let
            && matches!(arg_ty, Type::Struct(name) if is_audited_sync_send_type(name));
        if !already_sunk
            && !is_shared_sync_borrow
            && (param_is_sink || (arg.mode == ArgMode::Let && !self.is_type_copy(arg_ty)))
            && let Some(place) = extract_place(&arg.expr)
        {
            self.mark_place_moved_after_transfer(place, &arg.span, ctx);
        }
    }

    fn mark_place_moved_after_transfer(
        &mut self,
        place: &Place,
        span: &Span,
        ctx: &mut FnContext<'a>,
    ) {
        if let Some(info) = ctx.vars.get_mut(&place.root) {
            if info.is_inout_param {
                self.diagnostics.push(
                    Diagnostic::error(
                        DiagnosticCode::E1004InoutEscape,
                        span.clone(),
                        format!(
                            "cannot move `inout` parameter `{}` across a thread boundary",
                            place.root
                        ),
                        "`inout` parameters are borrowed from the caller and cannot be consumed/moved across threads.",
                    )
                    .with_suggestion(
                        "pass a `sink` parameter or clone into an owned `Send` value first",
                    ),
                );
            }
            info.ownership = OwnershipState::Moved {
                moved_at: span.clone(),
            };
            info.unhandled_err = None;
        }
    }

    /// Checks a scoped `Stmt::Parallel { branches, span }` block:
    /// - Requires `Capability::Spawn` (`E5002` if missing).
    /// - Checks each branch independently against outer bindings.
    /// - Forbids any two branches from conflictingly mutating (`Assign`, `IndexAssign`,
    ///   `inout`, `sink`, `BufWrite`/`BufFill`/`BufFreeze`) or read/write racing on overlapping
    ///   outer bindings (`E1003AliasingViolation`), while allowing concurrent `let` reads.
    fn check_parallel_branches(
        &mut self,
        branches: &[Vec<Stmt>],
        span: &Span,
        ctx: &mut FnContext<'a>,
    ) {
        if !has_spawn_capability(&ctx.func.using) {
            self.diagnostics.push(
                Diagnostic::error(
                    DiagnosticCode::E5002MissingSpawnCapability,
                    span.clone(),
                    format!(
                        "`parallel` block requires capability `using (Spawn)`, which is not available in `{}`",
                        ctx.func.name
                    ),
                    "ADR-12 requires explicit `using (Spawn)` capability for scoped `parallel` execution (never implicitly granted, even to `main`).",
                )
                .with_suggestion(format!(
                    "add `using (Spawn)` to the signature of `{}`",
                    ctx.func.name
                )),
            );
        }

        let outer_vars: BTreeSet<String> = ctx.vars.keys().cloned().collect();
        let mut branch_accesses: Vec<Vec<ParallelAccess>> = Vec::with_capacity(branches.len());
        for branch in branches {
            let mut shadowed = BTreeSet::new();
            let mut accesses = Vec::new();
            collect_parallel_accesses_stmts(branch, &outer_vars, &mut shadowed, &mut accesses);
            branch_accesses.push(accesses);
        }

        // Pairwise cross-branch exclusivity check: concurrent reads are allowed;
        // any overlapping write/inout/sink with another branch's read or write/inout/sink is E1003.
        let mut reported_conflicts: BTreeSet<(usize, usize, String)> = BTreeSet::new();
        for i in 0..branch_accesses.len() {
            for j in (i + 1)..branch_accesses.len() {
                for acc_i in &branch_accesses[i] {
                    for acc_j in &branch_accesses[j] {
                        if !acc_i.place.overlaps(&acc_j.place) {
                            continue;
                        }
                        if !acc_i.kind.is_exclusive() && !acc_j.kind.is_exclusive() {
                            continue;
                        }
                        let key = (i, j, acc_i.place.root.clone());
                        if !reported_conflicts.insert(key) {
                            continue;
                        }
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1003AliasingViolation,
                                acc_j.span.clone(),
                                format!(
                                    "conflicting parallel {} of outer binding `{}` in `parallel` branch #{}",
                                    acc_j.kind.as_str(),
                                    acc_j.place.display_path(),
                                    j + 1
                                ),
                                "ADR-12 Law of Exclusivity forbids mutating or moving an outer binding in one `parallel` branch while another branch reads or mutates an overlapping place.",
                            )
                            .with_related(
                                acc_i.span.clone(),
                                format!(
                                    "conflicting {} of `{}` occurs here in `parallel` branch #{}",
                                    acc_i.kind.as_str(),
                                    acc_i.place.display_path(),
                                    i + 1
                                ),
                            )
                            .with_suggestion(
                                "synchronize shared mutable state with `AtomicI64`/`MutexI64`, or mutate disjoint bindings/fields per branch",
                            ),
                        );
                    }
                }
            }
        }

        // Check each branch independently against the pre-parallel environment.
        let base_vars = ctx.vars.clone();
        let base_env = ctx.env.clone();
        let mut temp_counter = ctx.temp_counter;
        let mut branch_ctxs: Vec<FnContext<'a>> = Vec::with_capacity(branches.len());

        for branch in branches {
            let mut bctx = FnContext {
                func: ctx.func,
                vars: base_vars.clone(),
                env: base_env.clone(),
                temp_counter,
                loop_depth: 0,
                raw_mem_depth: ctx.raw_mem_depth,
            };
            self.check_stmts(branch, &mut bctx);
            temp_counter = bctx.temp_counter;
            branch_ctxs.push(bctx);
        }

        ctx.temp_counter = temp_counter;

        // Merge ownership, buffer states, and intervals of outer variables after join.
        let mutated_outer: BTreeSet<String> = branch_accesses
            .iter()
            .flat_map(|accs| accs.iter())
            .filter(|a| a.kind.is_exclusive())
            .map(|a| a.place.root.clone())
            .collect();

        let existing_keys: Vec<String> = ctx.vars.keys().cloned().collect();
        for k in existing_keys {
            let mut moved_at: Option<Span> = None;
            let mut any_cleared_err = false;
            let mut updated_buf: Option<BufState> = None;

            for (b_idx, bctx) in branch_ctxs.iter().enumerate() {
                if let Some(b_info) = bctx.vars.get(&k) {
                    if let OwnershipState::Moved { moved_at: sp } = &b_info.ownership
                        && moved_at.is_none()
                    {
                        moved_at = Some(sp.clone());
                    }
                    if b_info.unhandled_err.is_none() {
                        any_cleared_err = true;
                    }
                    let branch_mutated_k = branch_accesses[b_idx]
                        .iter()
                        .any(|a| a.kind.is_exclusive() && a.place.root == k);
                    if branch_mutated_k {
                        updated_buf = b_info.buf_state.clone();
                    }
                }
            }

            if let Some(dst) = ctx.vars.get_mut(&k) {
                if let Some(sp) = moved_at {
                    dst.ownership = OwnershipState::Moved { moved_at: sp };
                }
                if any_cleared_err {
                    dst.unhandled_err = None;
                }
                if let Some(buf) = updated_buf {
                    dst.buf_state = Some(buf);
                }
                if mutated_outer.contains(&k) {
                    ctx.env
                        .set_interval(k.clone(), default_interval_for_type(&dst.ty));
                }
            }
        }
    }

    /// ADR-12 MVS auto-`Send`: pure value types, audited sync primitives (`Atomic*`,
    /// `Mutex*`, `Channel*`, `JoinHandle`), and structs/enums without raw pointer
    /// fields (`*T` / `*var T`), bare references, pointer-bearing heap containers,
    /// or scoped lock guards (`MutexGuard*`) are `Send`.
    fn is_type_send(&self, ty: &Type) -> bool {
        let mut visited = BTreeSet::new();
        self.is_type_send_inner(ty, &mut visited)
    }

    fn is_type_send_inner(&self, ty: &Type, visited: &mut BTreeSet<String>) -> bool {
        match ty {
            Type::RawPtr { .. } | Type::BorrowedRef { .. } => false,
            Type::Unit
            | Type::Bool
            | Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::Isize
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::Usize
            | Type::F32
            | Type::F64
            | Type::Str
            | Type::Never
            | Type::Interface(_)
            | Type::FnPtr { .. } => true,
            Type::Slice(inner)
            | Type::Array { elem: inner, .. }
            | Type::UninitBuf { elem: inner, .. } => self.is_type_send_inner(inner, visited),
            Type::Fallible { ok, err } => {
                self.is_type_send_inner(ok, visited) && self.is_type_send_inner(err, visited)
            }
            Type::Struct(name) => {
                if is_non_send_guard_type(name) {
                    return false;
                }
                if is_audited_sync_send_type(name) {
                    return true;
                }
                if is_known_non_send_container(name) {
                    return false;
                }
                let key = format!("struct:{name}");
                if !visited.insert(key.clone()) {
                    return true;
                }
                let ok = if let Some(sdef) = self.structs.get(name.as_str()) {
                    sdef.fields
                        .iter()
                        .all(|f| self.is_type_send_inner(&f.ty, visited))
                } else {
                    true
                };
                visited.remove(&key);
                ok
            }
            Type::Enum(name) => {
                let key = format!("enum:{name}");
                if !visited.insert(key.clone()) {
                    return true;
                }
                let ok = if let Some(edef) = self.enums.get(name.as_str()) {
                    edef.variants.iter().all(|v| {
                        v.payload
                            .iter()
                            .all(|p| self.is_type_send_inner(p, visited))
                    })
                } else {
                    true
                };
                visited.remove(&key);
                ok
            }
        }
    }

    /// Returns true if values of `ty` are trivially copyable.
    /// Any struct or enum implementing `Drop` (directly or transitively) or containing
    /// raw pointer fields (`*T` / `*var T`) is non-Copy (move-only).
    fn is_type_copy(&self, ty: &Type) -> bool {
        let mut visited = BTreeSet::new();
        self.is_type_copy_inner(ty, &mut visited)
    }

    fn is_type_copy_inner(&self, ty: &Type, visited: &mut BTreeSet<String>) -> bool {
        match ty {
            Type::Unit
            | Type::Bool
            | Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::Isize
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::Usize
            | Type::F32
            | Type::F64
            | Type::Never
            | Type::RawPtr { .. }
            | Type::FnPtr { .. } => true,
            Type::Str
            | Type::Slice(_)
            | Type::UninitBuf { .. }
            | Type::Interface(_)
            | Type::BorrowedRef { .. } => false,
            Type::Array { elem, .. } => self.is_type_copy_inner(elem, visited),
            Type::Fallible { ok, err } => {
                self.is_type_copy_inner(ok, visited) && self.is_type_copy_inner(err, visited)
            }
            Type::Struct(name) => {
                if is_non_send_guard_type(name)
                    || is_known_non_send_container(name)
                    || self.types_with_drop.contains(name)
                {
                    return false;
                }
                let key = format!("struct:{name}");
                if !visited.insert(key.clone()) {
                    return true;
                }
                let ok = if let Some(sdef) = self.structs.get(name.as_str()) {
                    sdef.fields.iter().all(|f| {
                        !matches!(f.ty, Type::RawPtr { .. })
                            && self.is_type_copy_inner(&f.ty, visited)
                    })
                } else {
                    false
                };
                visited.remove(&key);
                ok
            }
            Type::Enum(name) => {
                if self.types_with_drop.contains(name) {
                    return false;
                }
                let key = format!("enum:{name}");
                if !visited.insert(key.clone()) {
                    return true;
                }
                let ok = if let Some(edef) = self.enums.get(name.as_str()) {
                    edef.variants.iter().all(|v| {
                        v.payload.iter().all(|p| {
                            !matches!(p, Type::RawPtr { .. }) && self.is_type_copy_inner(p, visited)
                        })
                    })
                } else {
                    false
                };
                visited.remove(&key);
                ok
            }
        }
    }

    /// Returns true if `ty` forbids implicit shallow copies (must move on assignment,
    /// return, or composite construction): any struct/enum implementing `Drop` (directly
    /// or transitively), any struct/enum containing raw pointer fields (`*T` / `*var T`),
    /// or any container holding such a type.
    fn is_move_only_type(&self, ty: &Type) -> bool {
        let mut visited = BTreeSet::new();
        self.is_move_only_type_inner(ty, &mut visited)
    }

    fn is_move_only_type_inner(&self, ty: &Type, visited: &mut BTreeSet<String>) -> bool {
        match ty {
            Type::Unit
            | Type::Bool
            | Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::Isize
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::Usize
            | Type::F32
            | Type::F64
            | Type::Str
            | Type::Never
            | Type::Slice(_)
            | Type::Interface(_)
            | Type::BorrowedRef { .. }
            | Type::RawPtr { .. }
            | Type::FnPtr { .. } => false,
            Type::UninitBuf { .. } => true,
            Type::Array { elem, .. } => self.is_move_only_type_inner(elem, visited),
            Type::Fallible { ok, err } => {
                self.is_move_only_type_inner(ok, visited)
                    || self.is_move_only_type_inner(err, visited)
            }
            Type::Struct(name) => {
                if self.types_with_drop.contains(name)
                    || is_non_send_guard_type(name)
                    || is_known_non_send_container(name)
                {
                    return true;
                }
                let key = format!("struct:{name}");
                if !visited.insert(key.clone()) {
                    return false;
                }
                let move_only = if let Some(sdef) = self.structs.get(name.as_str()) {
                    sdef.fields.iter().any(|f| {
                        self.type_contains_raw_ptr(&f.ty, visited)
                            || self.is_move_only_type_inner(&f.ty, visited)
                    })
                } else {
                    false
                };
                visited.remove(&key);
                move_only
            }
            Type::Enum(name) => {
                if self.types_with_drop.contains(name) {
                    return true;
                }
                let key = format!("enum:{name}");
                if !visited.insert(key.clone()) {
                    return false;
                }
                let move_only = if let Some(edef) = self.enums.get(name.as_str()) {
                    edef.variants.iter().any(|v| {
                        v.payload.iter().any(|p| {
                            self.type_contains_raw_ptr(p, visited)
                                || self.is_move_only_type_inner(p, visited)
                        })
                    })
                } else {
                    false
                };
                visited.remove(&key);
                move_only
            }
        }
    }

    fn type_contains_raw_ptr(&self, ty: &Type, visited: &mut BTreeSet<String>) -> bool {
        match ty {
            Type::RawPtr { .. } => true,
            Type::Array { elem, .. } | Type::Slice(elem) | Type::UninitBuf { elem, .. } => {
                self.type_contains_raw_ptr(elem, visited)
            }
            Type::Fallible { ok, err } => {
                self.type_contains_raw_ptr(ok, visited) || self.type_contains_raw_ptr(err, visited)
            }
            Type::Struct(name) => {
                let key = format!("rawptr_struct:{name}");
                if !visited.insert(key.clone()) {
                    return false;
                }
                let has_ptr = if let Some(sdef) = self.structs.get(name.as_str()) {
                    sdef.fields
                        .iter()
                        .any(|f| self.type_contains_raw_ptr(&f.ty, visited))
                } else {
                    false
                };
                visited.remove(&key);
                has_ptr
            }
            Type::Enum(name) => {
                let key = format!("rawptr_enum:{name}");
                if !visited.insert(key.clone()) {
                    return false;
                }
                let has_ptr = if let Some(edef) = self.enums.get(name.as_str()) {
                    edef.variants.iter().any(|v| {
                        v.payload
                            .iter()
                            .any(|p| self.type_contains_raw_ptr(p, visited))
                    })
                } else {
                    false
                };
                visited.remove(&key);
                has_ptr
            }
            _ => false,
        }
    }

    /// Marks the source binding as moved when `expr` yields a place of a move-only type.
    fn consume_if_move_only(
        &mut self,
        expr: &Expr,
        ty: &Type,
        move_span: &Span,
        ctx: &mut FnContext<'a>,
    ) {
        if !self.is_move_only_type(ty) {
            return;
        }
        let mut shadowed = BTreeSet::new();
        self.consume_if_move_only_inner(expr, ty, move_span, ctx, &mut shadowed);
    }

    fn consume_if_move_only_inner(
        &mut self,
        expr: &Expr,
        ty: &Type,
        move_span: &Span,
        ctx: &mut FnContext<'a>,
        shadowed: &mut BTreeSet<String>,
    ) {
        match expr {
            Expr::Place(place) => {
                if shadowed.contains(&place.root) {
                    return;
                }
                if let Some(info) = ctx.vars.get_mut(&place.root) {
                    if info.is_inout_param {
                        self.diagnostics.push(
                            Diagnostic::error(
                                DiagnosticCode::E1004InoutEscape,
                                move_span.clone(),
                                format!(
                                    "cannot move out of `inout` parameter `{}` of move-only type `{ty}`",
                                    place.root
                                ),
                                "`inout` parameters are borrowed from the caller and cannot be moved out.",
                            )
                            .with_suggestion(
                                "pass by `inout` or `let`, or change the parameter to `sink`",
                            ),
                        );
                    }
                    if matches!(info.ownership, OwnershipState::Initialized) {
                        info.ownership = OwnershipState::Moved {
                            moved_at: move_span.clone(),
                        };
                    }
                    info.unhandled_err = None;
                }
            }
            Expr::Block {
                stmts,
                tail: Some(tail_expr),
                ..
            } => {
                let mut added = Vec::new();
                for stmt in stmts {
                    if let Stmt::Let { name, .. } = stmt
                        && shadowed.insert(name.clone())
                    {
                        added.push(name.clone());
                    }
                }
                self.consume_if_move_only_inner(tail_expr, ty, move_span, ctx, shadowed);
                for name in added {
                    shadowed.remove(&name);
                }
            }
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.consume_if_move_only_inner(then_branch, ty, move_span, ctx, shadowed);
                if let Some(else_expr) = else_branch {
                    self.consume_if_move_only_inner(else_expr, ty, move_span, ctx, shadowed);
                }
            }
            Expr::Match { arms, .. } => {
                for arm in arms {
                    let mut added = Vec::new();
                    if let MatchPattern::Variant { bindings, .. } = &arm.pattern {
                        for b in bindings {
                            if shadowed.insert(b.clone()) {
                                added.push(b.clone());
                            }
                        }
                    }
                    self.consume_if_move_only_inner(&arm.body, ty, move_span, ctx, shadowed);
                    for b in added {
                        shadowed.remove(&b);
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_std_module_name(name: &str) -> bool {
    name == "std" || name.starts_with("std.")
}

fn is_std_source_file(file: &str) -> bool {
    let norm = file.replace('\\', "/");
    norm.ends_with(".fmx") && (norm.starts_with("std/") || norm.contains("/std/"))
}

fn parse_raw_capability_name(raw: &str) -> Option<Capability> {
    if raw.eq_ignore_ascii_case("mem") {
        Some(Capability::Mem)
    } else if raw.eq_ignore_ascii_case("asm") {
        Some(Capability::Asm)
    } else if raw.eq_ignore_ascii_case("ffi") {
        Some(Capability::Ffi)
    } else {
        None
    }
}

fn unsigned_fixed_bits(ty: &Type) -> Option<u32> {
    match ty {
        Type::U8 => Some(8),
        Type::U16 => Some(16),
        Type::U32 => Some(32),
        Type::U64 => Some(64),
        _ => None,
    }
}

fn collect_direct_callees_stmts<'a>(stmts: &'a [Stmt], out: &mut BTreeSet<&'a str>) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::Yield { value, .. }
            | Stmt::Expr { expr: value, .. } => collect_direct_callees_expr(value, out),
            Stmt::IndexAssign {
                target,
                index,
                value,
                ..
            } => {
                collect_direct_callees_expr(target, out);
                collect_direct_callees_expr(index, out);
                collect_direct_callees_expr(value, out);
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                collect_direct_callees_expr(cond, out);
                collect_direct_callees_stmts(then_branch, out);
                collect_direct_callees_stmts(else_branch, out);
            }
            Stmt::While { cond, body, .. } => {
                collect_direct_callees_expr(cond, out);
                collect_direct_callees_stmts(body, out);
            }
            Stmt::BoundedLoop {
                max_iters, body, ..
            } => {
                if let Some(m) = max_iters {
                    collect_direct_callees_expr(m, out);
                }
                collect_direct_callees_stmts(body, out);
            }
            Stmt::ForRange {
                start, end, body, ..
            } => {
                collect_direct_callees_expr(start, out);
                collect_direct_callees_expr(end, out);
                collect_direct_callees_stmts(body, out);
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    collect_direct_callees_expr(v, out);
                }
            }
            Stmt::RawBlock { body, .. } => collect_direct_callees_stmts(body, out),
            Stmt::Parallel { branches, .. } => {
                for b in branches {
                    collect_direct_callees_stmts(b, out);
                }
            }
            Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::WhereCheck { .. } => {}
        }
    }
}

fn collect_direct_callees_expr<'a>(expr: &'a Expr, out: &mut BTreeSet<&'a str>) {
    match expr {
        Expr::Call { callee, args, .. } => {
            out.insert(callee.as_str());
            for a in args {
                collect_direct_callees_expr(&a.expr, out);
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_direct_callees_expr(lhs, out);
            collect_direct_callees_expr(rhs, out);
        }
        Expr::Unary { operand: e, .. }
        | Expr::Try { expr: e, .. }
        | Expr::OkVal { expr: e, .. }
        | Expr::ErrVal { expr: e, .. }
        | Expr::Fail { expr: e, .. }
        | Expr::Cast { expr: e, .. }
        | Expr::SliceLen { target: e, .. } => collect_direct_callees_expr(e, out),
        Expr::Catch {
            expr: e, fallback, ..
        } => {
            collect_direct_callees_expr(e, out);
            collect_direct_callees_expr(fallback, out);
        }
        Expr::StructInit { fields, .. } => {
            for (_, e) in fields {
                collect_direct_callees_expr(e, out);
            }
        }
        Expr::ArrayLit { elems, .. }
        | Expr::EnumConstruct { payload: elems, .. }
        | Expr::ArithIntrinsic { args: elems, .. }
        | Expr::BitfieldIntrinsic { args: elems, .. } => {
            for e in elems {
                collect_direct_callees_expr(e, out);
            }
        }
        Expr::Index { target, index, .. } => {
            collect_direct_callees_expr(target, out);
            collect_direct_callees_expr(index, out);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_direct_callees_expr(scrutinee, out);
            for a in arms {
                collect_direct_callees_expr(&a.body, out);
            }
        }
        Expr::Block { stmts, tail, .. } | Expr::RawBlock { stmts, tail, .. } => {
            collect_direct_callees_stmts(stmts, out);
            if let Some(t) = tail {
                collect_direct_callees_expr(t, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_direct_callees_expr(cond, out);
            collect_direct_callees_expr(then_branch, out);
            if let Some(eb) = else_branch {
                collect_direct_callees_expr(eb, out);
            }
        }
        Expr::BufWrite { index, value, .. } => {
            collect_direct_callees_expr(index, out);
            collect_direct_callees_expr(value, out);
        }
        Expr::BufFill { value, .. } => collect_direct_callees_expr(value, out),
        Expr::BufRead { index, .. } => collect_direct_callees_expr(index, out),
        Expr::MemIntrinsic { kind, .. } => match kind {
            MemIntrinsicKind::PtrOf { expr }
            | MemIntrinsicKind::PtrMut { expr, .. }
            | MemIntrinsicKind::IntToPtr { addr: expr, .. }
            | MemIntrinsicKind::PtrToInt { ptr: expr }
            | MemIntrinsicKind::VolatileRead { ptr: expr, .. } => {
                collect_direct_callees_expr(expr, out);
            }
            MemIntrinsicKind::VolatileWrite { ptr, value, .. } => {
                collect_direct_callees_expr(ptr, out);
                collect_direct_callees_expr(value, out);
            }
        },
        Expr::MmioIntrinsic { kind, .. } => match kind {
            MmioIntrinsicKind::Bind { addr, .. } => collect_direct_callees_expr(addr, out),
            MmioIntrinsicKind::Read { reg_expr, .. } => collect_direct_callees_expr(reg_expr, out),
            MmioIntrinsicKind::Write {
                reg_expr, value, ..
            } => {
                collect_direct_callees_expr(reg_expr, out);
                collect_direct_callees_expr(value, out);
            }
        },
        Expr::Lit { .. }
        | Expr::Place(_)
        | Expr::Sink { .. }
        | Expr::BorrowInout { .. }
        | Expr::UninitBufNew { .. }
        | Expr::BufFreeze { .. } => {}
    }
}
