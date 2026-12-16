//! Call analysis and reserved-builtin checks — split from `mod.rs`.

use super::{
    FuncCtx, Scope, Sema, emit_builtin_call, emit_bytes_materialize, emit_str_materialize,
    materialize_name, with_struct_shape_notes,
};
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::tir::{ParamMode, TirRef};
use ryo_core::types::{StringId, TypeId, VariantKind};
use ryo_core::uir::{CallView, InstData, InstRef, InstTag, Span};

use super::{DeclId, NeverMode, SemaExprContext, analyze_expr_with};

pub(crate) enum CallPlan {
    StrMaterialize,
    BytesMaterialize,
    Builtin(&'static crate::builtins::BuiltinFunction),
    Error,
    UndefinedFunction {
        name_id: StringId,
        carriers: Vec<(StringId, VariantKind)>,
    },
    User {
        callee: DeclId,
        expected: Vec<TypeId>,
        modes: Vec<ParamMode>,
        return_type: TypeId,
    },
}

impl CallPlan {
    pub(super) fn expected(&self) -> Option<&[TypeId]> {
        match self {
            Self::User { expected, .. } => Some(expected),
            _ => None,
        }
    }
}

fn analyze_call_args(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    view: &CallView<'_>,
    expected: Option<&[TypeId]>,
    context: SemaExprContext,
) -> Vec<TirRef> {
    view.args
        .iter()
        .enumerate()
        .map(|(index, arg)| {
            if let Some(target) = expected.and_then(|types| types.get(index))
                && sema.uir.inst(arg).tag == InstTag::StructLit
            {
                super::analyze_struct_lit_with_target_and_context(
                    sema,
                    fcx,
                    scope,
                    arg,
                    *target,
                    context.child(),
                )
            } else {
                analyze_expr_with(sema, fcx, scope, arg, NeverMode::Reject, context.child())
            }
        })
        .collect()
}

pub(crate) fn prepare_call(sema: &mut Sema<'_>, view: &CallView<'_>, span: Span) -> CallPlan {
    let name_id = view.name;
    let names = sema.names;

    if name_id == names.str_ && !sema.name_to_decl.contains_key(&name_id) {
        return CallPlan::StrMaterialize;
    }
    if name_id == names.bytes && !sema.name_to_decl.contains_key(&name_id) {
        return CallPlan::BytesMaterialize;
    }
    if let Some(&(_, builtin)) = sema.builtin_by_id.iter().find(|&&(id, _)| id == name_id) {
        return CallPlan::Builtin(builtin);
    }
    if check_reserved_name(
        sema,
        name_id,
        span,
        "is a syntactic construct, not a callable function; use `for i in range(start, end):`",
    ) {
        return CallPlan::Error;
    }

    let callee = match sema.name_to_decl.get(&name_id).copied() {
        Some(d) => d,
        None => {
            let carriers = enum_variant_carriers(sema, name_id);
            return CallPlan::UndefinedFunction { name_id, carriers };
        }
    };
    if let Err(error) = sema.context.declarations().function(callee) {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::InternalError,
            format!(
                "invalid declaration identity for '{}': {error}",
                sema.pool.str(name_id)
            ),
        ));
        return CallPlan::Error;
    }
    if super::error_inference::is_inferred(sema, callee)
        && !super::error_inference::inferred_callee_is_ready(sema, callee, span)
    {
        return CallPlan::Error;
    }

    let callee_modes: Vec<ParamMode> = sema.uir.func_bodies[sema.body_index(callee)]
        .params
        .iter()
        .map(|p| p.mode)
        .collect();
    let sig = sema
        .signatures
        .get(&callee)
        .expect("signature must be present once decl exists");
    let expected: Vec<TypeId> = sig.params.clone();
    let return_type = sig.return_type;
    let modes: Vec<ParamMode> = if view.args.len() == callee_modes.len() {
        callee_modes
    } else {
        vec![ParamMode::Borrow; view.args.len()]
    };
    CallPlan::User {
        callee,
        expected,
        modes,
        return_type,
    }
}

pub(crate) fn check_call(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    view: &CallView<'_>,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    let plan = prepare_call(sema, view, span);
    let arg_tirs = analyze_call_args(sema, fcx, scope, view, plan.expected(), context);
    finish_call(sema, fcx, scope, view, span, plan, arg_tirs)
}

pub(crate) fn finish_call(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    view: &CallView<'_>,
    span: Span,
    plan: CallPlan,
    arg_tirs: Vec<TirRef>,
) -> TirRef {
    let name_id = view.name;
    match &plan {
        CallPlan::StrMaterialize => {
            return emit_str_materialize(sema, fcx, view, &arg_tirs, span);
        }
        CallPlan::BytesMaterialize => {
            return emit_bytes_materialize(sema, fcx, view, &arg_tirs, span);
        }
        CallPlan::Builtin(builtin) => {
            return emit_builtin_call(sema, fcx, scope, view, &arg_tirs, span, builtin);
        }
        CallPlan::UndefinedFunction { name_id, carriers } => {
            if carriers.is_empty() {
                if !super::errors::is_rejected_error_declaration(sema, *name_id) {
                    sema.sink.emit(Diag::error(
                        span,
                        DiagCode::UndefinedFunction,
                        format!("undefined function: '{}'", sema.pool.str(*name_id)),
                    ));
                }
            } else {
                let name = sema.pool.str(*name_id).to_string();
                let mut list = carriers
                    .iter()
                    .take(3)
                    .map(|&(e, _)| format!("'{}'", sema.pool.str(e)))
                    .collect::<Vec<_>>()
                    .join(", ");
                if carriers.len() > 3 {
                    list.push_str(", …");
                }
                let (first, kind) = carriers[0];
                let first = sema.pool.str(first);
                let plural = if carriers.len() > 1 { "s" } else { "" };
                let example = match kind {
                    VariantKind::Unit => format!("{first}.{name}"),
                    VariantKind::Tuple => format!("{first}.{name}(...)"),
                    VariantKind::Named => format!("{first}.{name}{{field=value}}"),
                };
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::UndefinedFunction,
                    format!(
                        "'{name}' is a variant of enum{plural} {list} — construct it as {example}"
                    ),
                ));
            }
            return fcx.builder.unreachable(sema.pool.error_type(), span);
        }
        CallPlan::Error => return fcx.builder.unreachable(sema.pool.error_type(), span),
        CallPlan::User { .. } => {}
    }
    let CallPlan::User {
        callee,
        expected,
        modes,
        return_type,
    } = plan
    else {
        unreachable!()
    };

    // Per-argument validation may replace an arg's TirRef with a
    // conversion inst (M8.4 §3.4), so the call is built from this
    // copy rather than the incoming slice.
    let mut converted: Vec<TirRef> = arg_tirs.to_vec();
    let errors_before = sema.sink.error_count();
    let mut has_error_arg = false;

    if view.args.len() != expected.len() {
        // arity must match the signature — no variadic parameters (spec §6.1.2)
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            format!(
                "call to '{}' has wrong arity: expected {} argument(s), got {}",
                sema.pool.str(name_id),
                expected.len(),
                view.args.len(),
            ),
        ));
    } else {
        for (idx, ((arg_uir, arg_tir), &exp_ty)) in view
            .args
            .iter()
            .zip(arg_tirs.iter())
            .zip(expected.iter())
            .enumerate()
        {
            // W0003 case A (M8.4.1.2, generalized M8.4.2): a
            // `str(view)` / `bytes(bview)` materialize call sitting
            // directly in a borrowed owner parameter's argument
            // position is redundant — the view would pass via the P6'
            // re-borrow below (cap=0, no allocation). Borrow-mode only:
            // `move`/`inout` params cannot be served by the re-borrow.
            // The `ty_of == exp_ty` guard keeps error paths
            // warning-free.
            if modes[idx] == ParamMode::Borrow
                && fcx.builder.ty_of(*arg_tir) == exp_ty
                && let Some(owner_name) = materialize_name(sema, arg_uir)
            {
                let owner_ty = match owner_name {
                    "str" => sema.pool.str_(),
                    _ => sema.pool.bytes(),
                };
                if exp_ty == owner_ty {
                    sema.warnings.push(Diag::warning(
                        sema.uir.span(arg_uir),
                        DiagCode::RedundantMaterialize,
                        format!(
                            "redundant `{owner_name}(...)` — views pass to `{owner_name}` parameters via the re-borrow with no allocation (drop the `{owner_name}(...)` call)"
                        ),
                    ));
                }
            }
            let actual = fcx.builder.ty_of(*arg_tir);
            let arg_tir =
                if super::errors::is_error_union(sema, exp_ty) && modes[idx] != ParamMode::Inout {
                    let v = super::errors::coerce_to_error_union(
                        sema,
                        fcx,
                        *arg_tir,
                        exp_ty,
                        sema.uir.span(arg_uir),
                    );
                    converted[idx] = v;
                    v
                } else if sema.pool.is_view(actual)
                    && sema.pool.view_owner(actual) == Some(exp_ty)
                    && modes[idx] == ParamMode::Borrow
                {
                    // P6': view → owner param re-borrows (cap=0, no copy),
                    // call-scoped — same shape as the owner → view
                    // conversion below. Borrow-mode only: a `move` param
                    // would let the view escape the call (E2), and an
                    // `inout` param is rejected by the `&` check below.
                    let v = fcx
                        .builder
                        .view_as_owner(*arg_tir, exp_ty, sema.uir.span(arg_uir));
                    converted[idx] = v;
                    v
                } else if sema.pool.owner_view(actual) == Some(exp_ty) {
                    // Implicit `str → strview` view conversion (§3.4): passing an
                    // owned `str` to a `strview` parameter drops the `cap` word —
                    // a representation coercion, not a copy. Routed through the
                    // pool's owner → view table, not a bare kind comparison.
                    let v = fcx
                        .builder
                        .to_view(*arg_tir, exp_ty, sema.uir.span(arg_uir));
                    converted[idx] = v;
                    v
                } else {
                    *arg_tir
                };
            let actual = fcx.builder.ty_of(arg_tir);
            has_error_arg |= sema.pool.is_error(actual);
            if !sema.pool.compatible(actual, exp_ty) {
                sema.sink.emit(with_struct_shape_notes(
                    Diag::error(
                        sema.uir.span(arg_uir),
                        DiagCode::TypeMismatch,
                        format!(
                            "call to '{}': argument {} has type '{}', expected '{}'",
                            sema.pool.str(name_id),
                            idx + 1,
                            sema.pool.display(actual),
                            sema.pool.display(exp_ty),
                        ),
                    ),
                    sema.pool,
                    exp_ty,
                    actual,
                ));
            }

            if modes[idx] == ParamMode::Move && sema.pool.is_view(actual) {
                sema.sink.emit(
                    Diag::error(
                        span,
                        DiagCode::ViewEscape,
                        "cannot pass a slice to a `move` parameter",
                    )
                    .with_help("slices are non-escaping; pass by default (borrow), or take an owned `str` parameter"),
                );
            }

            // --- M8.3: `&`/`inout` agreement + mutable-lvalue validation ---
            let arg_is_borrow = matches!(sema.uir.inst(arg_uir).tag, InstTag::Borrow);
            let param_is_inout = modes[idx] == ParamMode::Inout;
            if arg_is_borrow && !param_is_inout {
                sema.sink.emit(
                    Diag::error(
                        sema.uir.span(arg_uir),
                        DiagCode::BorrowMismatch,
                        format!(
                            "argument {} is passed by `&` but parameter is not `inout`",
                            idx + 1
                        ),
                    )
                    .with_help("remove the `&`, or declare the parameter `inout`"),
                );
            } else if !arg_is_borrow && param_is_inout {
                sema.sink.emit(
                    Diag::error(
                        sema.uir.span(arg_uir),
                        DiagCode::BorrowMismatch,
                        format!(
                            "`inout` parameter {} requires `&` at the call site",
                            idx + 1
                        ),
                    )
                    .with_help("pass the argument as `&name` to mark the mutation"),
                );
            } else if arg_is_borrow {
                // Parameter is `inout` and arg is `&expr`: validate the
                // borrow target is an assignable lvalue.
                let inner = match sema.uir.inst(arg_uir).data {
                    InstData::Borrow(inner) => inner,
                    _ => unreachable!("Borrow must carry InstData::Borrow"),
                };
                if let Some(reason) = borrow_target_reason(sema, scope, inner) {
                    sema.sink.emit(Diag::error(
                        sema.uir.span(arg_uir),
                        DiagCode::BorrowMismatch,
                        format!("cannot borrow this expression as mutable: {}", reason),
                    ));
                }
            }
        }
    }
    if has_error_arg || sema.sink.error_count() != errors_before {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    let call = fcx
        .builder
        .call(callee, name_id, &converted, &modes, return_type, span);
    if super::error_inference::is_inferred(sema, callee) {
        fcx.inferred_call_dependencies.insert(call, callee);
    }
    call
}

/// Returns `None` if `inner` is an assignable lvalue (a `mut` local or
/// an `inout` parameter), else a human reason why it is not borrowable
/// as mutable (M8.3). A `FieldAccess` chain (M9) resolves to its ROOT
/// binding: `&p.x` borrows `p` mutably, so `p` must be `mut`. Each
/// hop's validity (struct type, field name) is enforced by the
/// `FieldAccess` expression analysis — this function only checks the
/// root's mutability.
pub(crate) fn borrow_target_reason(
    sema: &Sema<'_>,
    scope: &Scope,
    inner: InstRef,
) -> Option<String> {
    let mut root = inner;
    loop {
        match sema.uir.inst(root).data {
            InstData::FieldAccess { object, .. } => root = object,
            InstData::Var(name) => {
                return match scope.lookup_full(name) {
                    Some(binding) if binding.mutable => None,
                    Some(_) => Some(format!("`{}` is not declared `mut`", sema.pool.str(name))),
                    None => Some(format!("`{}` is not defined", sema.pool.str(name))),
                };
            }
            _ => return Some("only `mut` variables can be borrowed as mutable".to_string()),
        }
    }
}

pub(crate) fn check_reserved_name(
    sema: &mut Sema<'_>,
    name_id: StringId,
    span: Span,
    message: &str,
) -> bool {
    // `RESERVED_NAMES` is exactly `["range"]`; the comparison is a
    // `StringId` equality against the id interned at `Sema::new`.
    // `pool.str` is only reached on the diagnostic paths.
    if name_id == sema.names.range {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ReservedBuiltinName,
            format!("'{}' {}", sema.pool.str(name_id), message),
        ));
        return true;
    }
    // Compiler-internal names (destructuring temps, runtime shims)
    // all live under `__ryo_`. Rejecting the prefix at EVERY user
    // declaration path — variable, parameter, loop variable,
    // pattern binding, function name — means user source can never
    // introduce a name the compiler also mints, so the temp side
    // table that resolves before the scope walk can never hijack a
    // user binding. Same code and message as the function-name
    // reservation in `resolve_signatures`.
    let name = sema.pool.str(name_id);
    if name.starts_with("__ryo_") {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ReservedIdentifier,
            format!(
                "identifiers starting with '__ryo_' are reserved for the compiler runtime: '{}'",
                name,
            ),
        ));
        return true;
    }
    false
}

/// Every declared enum that has a variant named `variant`, sorted by
/// name so the diagnostic text is deterministic (the enum table is a
/// HashMap), paired with that variant's payload shape so the
/// "did you forget the enum?" recovery can render the construction
/// form that actually applies (braces for named payloads, parens for
/// tuple payloads, no argument list for unit variants). Failed enums
/// ride along error-typed in `enum_types` after nominal resolution;
/// `enum_view` would trip its Enum-tag
/// assert on one, so error types are skipped — their own diagnostic
/// is already in the sink.
fn enum_variant_carriers(sema: &Sema<'_>, variant: StringId) -> Vec<(StringId, VariantKind)> {
    let mut carriers: Vec<(StringId, VariantKind)> = sema
        .enum_types
        .iter()
        .filter_map(|(&ename, ety)| {
            if *ety == sema.pool.error_type() {
                return None;
            }
            sema.pool
                .enum_view(*ety)
                .variants()
                .find(|v| v.name == variant)
                .map(|v| (ename, v.kind))
        })
        .collect();
    carriers.sort_by(|a, b| sema.pool.str(a.0).cmp(sema.pool.str(b.0)));
    carriers
}
