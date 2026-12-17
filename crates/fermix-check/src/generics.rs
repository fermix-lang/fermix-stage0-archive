//! Definition-site generic type bound checker (ADR-02).
//!
//! Runs **before** monomorphization so generic functions, structs, and enums are
//! statically checked against their declared `where T: Interface` bounds even
//! when uninstantiated.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::diag::{CheckReport, Diagnostic, DiagnosticCode};
use crate::hir::InterfaceDef;
use crate::span::Span;

/// A method invocation observed inside a generic function body on a receiver
/// whose declared type is a generic type parameter (e.g. `x.area()` where `x: T`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericMethodCallSite {
    pub receiver_param: String,
    pub type_param: String,
    pub method_name: String,
    pub arg_count: usize,
    pub span: Span,
}

/// A generic function signature and its observed type-parameter method calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericFnSpec {
    pub name: String,
    pub type_params: Vec<String>,
    /// `type_param -> [InterfaceName, ...]` declared in `where T: I1 + I2`.
    pub bounds: BTreeMap<String, Vec<(String, Span)>>,
    pub method_calls: Vec<GenericMethodCallSite>,
    pub span: Span,
}

/// An explicit instantiation site `callee::[ConcreteType, ...](...)` observed
/// in the module prior to monomorphization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericInstantiationSite {
    pub callee: String,
    pub concrete_type_args: Vec<String>,
    pub span: Span,
}

/// Complete definition-site generic checking input lowered from AST prior to
/// monomorphization.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenericCheckInput {
    pub interfaces: Vec<InterfaceDef>,
    /// `(interface_name, concrete_type_name)` pairs implemented in the module.
    pub impl_pairs: BTreeSet<(String, String)>,
    pub generic_fns: Vec<GenericFnSpec>,
    pub instantiations: Vec<GenericInstantiationSite>,
}

/// Built-in interfaces always available in Fermix v0.2 without manual declaration.
fn builtin_interface_methods(iface: &str) -> Option<&'static [(&'static str, usize)]> {
    match iface {
        "Drop" => Some(&[("drop", 0)]),
        "Copy" => Some(&[]),
        _ => None,
    }
}

/// Verifies generic function definitions against their `where T: Interface`
/// bounds and validates explicit instantiation sites **before** monomorphization.
pub fn check_generic_definitions(input: &GenericCheckInput) -> CheckReport {
    let mut diagnostics = Vec::new();

    // Index declared interface methods: interface_name -> (method_name -> non-self arg count)
    let mut iface_methods: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for iface in &input.interfaces {
        let mut methods = HashMap::new();
        for m in &iface.methods {
            let non_self_args = m.params.len().saturating_sub(1);
            methods.insert(m.name.clone(), non_self_args);
        }
        iface_methods.insert(iface.name.clone(), methods);
    }

    let mut fn_by_name: HashMap<&str, &GenericFnSpec> = HashMap::new();
    for gfn in &input.generic_fns {
        fn_by_name.insert(gfn.name.as_str(), gfn);
    }

    // 1. Validate bounds and method calls at every generic definition site
    //    (including uninstantiated generic functions!).
    for gfn in &input.generic_fns {
        for (tp, bound_list) in &gfn.bounds {
            if !gfn.type_params.iter().any(|p| p == tp) {
                if let Some((_, bspan)) = bound_list.first() {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3008GenericBoundViolation,
                            bspan.clone(),
                            format!(
                                "`where` bound references undeclared type parameter `{tp}` on generic function `{}`",
                                gfn.name
                            ),
                            "Definition-site generic checking requires every bounded type parameter to appear in `[...]`.",
                        )
                        .with_suggestion(format!("add `{tp}` to `fn {}[{tp}](...)`", gfn.name)),
                    );
                }
                continue;
            }
            for (iface_name, bspan) in bound_list {
                if !iface_methods.contains_key(iface_name)
                    && builtin_interface_methods(iface_name).is_none()
                {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3008GenericBoundViolation,
                            bspan.clone(),
                            format!(
                                "unknown interface `{iface_name}` in `where` bound `{tp}: {iface_name}` on `{}`",
                                gfn.name
                            ),
                            "Generic bounds must reference a declared or built-in interface.",
                        )
                        .with_suggestion(format!("declare `interface {iface_name} {{ ... }}`")),
                    );
                }
            }
        }

        for call in &gfn.method_calls {
            let bound_ifaces: Vec<&str> = gfn
                .bounds
                .get(&call.type_param)
                .map(|list| list.iter().map(|(n, _)| n.as_str()).collect())
                .unwrap_or_default();

            let mut matched_arity: Option<usize> = None;
            for iface_name in &bound_ifaces {
                if let Some(methods) = iface_methods.get(*iface_name)
                    && let Some(&expected_args) = methods.get(&call.method_name)
                {
                    matched_arity = Some(expected_args);
                    break;
                }
                if let Some(builtins) = builtin_interface_methods(iface_name)
                    && let Some(&(_, expected_args)) =
                        builtins.iter().find(|(m, _)| *m == call.method_name)
                {
                    matched_arity = Some(expected_args);
                    break;
                }
            }

            match matched_arity {
                None => {
                    let bounds_desc = if bound_ifaces.is_empty() {
                        "none".to_string()
                    } else {
                        bound_ifaces.join(" + ")
                    };
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3008GenericBoundViolation,
                            call.span.clone(),
                            format!(
                                "method `{}` is not guaranteed for type parameter `{}` in generic function `{}` (bounds: {bounds_desc})",
                                call.method_name, call.type_param, gfn.name
                            ),
                            "Fermix checks generic function bodies at the definition site against declared `where` interface bounds prior to monomorphization.",
                        )
                        .with_related(
                            gfn.span.clone(),
                            format!("generic function `{}` declared here", gfn.name),
                        )
                        .with_suggestion(format!(
                            "add an interface bound containing `{}` to `where {}: ...`",
                            call.method_name, call.type_param
                        )),
                    );
                }
                Some(expected) if expected != call.arg_count => {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3008GenericBoundViolation,
                            call.span.clone(),
                            format!(
                                "method `{}` on type parameter `{}` expects {expected} argument(s), found {}",
                                call.method_name, call.type_param, call.arg_count
                            ),
                            "Method call arguments must match the bounded interface signature at the generic definition site.",
                        ),
                    );
                }
                Some(_) => {}
            }
        }
    }

    // 2. Validate explicit instantiation sites against declared `where` bounds.
    for inst in &input.instantiations {
        let Some(gfn) = fn_by_name.get(inst.callee.as_str()) else {
            continue;
        };
        for (tp, concrete) in gfn.type_params.iter().zip(inst.concrete_type_args.iter()) {
            let Some(bound_list) = gfn.bounds.get(tp) else {
                continue;
            };
            for (iface_name, bspan) in bound_list {
                if iface_name == "Copy" && is_primitive_copy(concrete) {
                    continue;
                }
                if !input
                    .impl_pairs
                    .contains(&(iface_name.clone(), concrete.clone()))
                {
                    diagnostics.push(
                        Diagnostic::error(
                            DiagnosticCode::E3008GenericBoundViolation,
                            inst.span.clone(),
                            format!(
                                "type `{concrete}` does not implement interface `{iface_name}` required by `{}::[...]`",
                                inst.callee
                            ),
                            format!(
                                "Generic parameter `{tp}` of `{}` requires `where {tp}: {iface_name}`.",
                                inst.callee
                            ),
                        )
                        .with_related(
                            bspan.clone(),
                            format!("bound `{tp}: {iface_name}` declared here"),
                        )
                        .with_suggestion(format!("implement `impl {iface_name} for {concrete} {{ ... }}`")),
                    );
                }
            }
        }
    }

    CheckReport {
        diagnostics,
        contracts: Vec::new(),
        inferred_locals: HashMap::new(),
        types_with_drop: BTreeSet::new(),
        drop_schedule: BTreeMap::new(),
    }
}

fn is_primitive_copy(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "char"
            | "unit"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
    )
}
