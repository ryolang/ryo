use super::expr::candidates::{Candidate, ResolvedErrorConstruct};
use super::{FuncCtx, NeverMode, Scope, Sema, SemaExprContext, analyze_expr_with, check_call};
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::tir::{
    Discriminant, MatchBinding, TirData, TirRef, TirTag, TypedMatchArm, TypedMatchBody,
};
use ryo_core::types::{StringId, TypeId, TypeKind, VariantKind};
use ryo_core::uir::{CallView, ExtraList, InstData, InstRef, Span};

pub(super) fn is_error_union(sema: &Sema<'_>, ty: TypeId) -> bool {
    matches!(
        sema.pool.kind(ty),
        TypeKind::ErrorUnion | TypeKind::InferredErrorUnion
    )
}

pub(super) fn is_rejected_error_declaration(sema: &Sema<'_>, name: StringId) -> bool {
    sema.error_types.get(&name).is_some_and(|&ty| {
        sema.pool.is_error(ty)
            || !sema
                .pool
                .str(name)
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_uppercase)
    })
}

pub(super) fn analyze_error_message(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    args_empty: bool,
    receiver: TirRef,
    span: Span,
) -> TirRef {
    if !args_empty {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            "message() takes no arguments",
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    fcx.builder.push_typed(
        TirTag::ErrorMessage,
        TirData::UnOp(receiver),
        sema.pool.str_(),
        span,
    )
}

pub(super) fn analyze_catch(
    sema: &mut Sema,
    fcx: &mut FuncCtx,
    scope: &Scope,
    r: InstRef,
    context: SemaExprContext,
) -> TirRef {
    super::match_::analyze_catch(sema, fcx, scope, r, context)
}

pub(super) fn analyze_try(
    sema: &mut Sema,
    fcx: &mut FuncCtx,
    scope: &Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    let operand_ref = match fcx.uir().inst(r).data {
        InstData::UnOp(operand) => operand,
        _ => unreachable!("Try must carry InstData::UnOp"),
    };
    let operand = analyze_expr_with(
        sema,
        fcx,
        scope,
        operand_ref,
        NeverMode::Reject,
        context.child(),
    );
    let operand_ty = fcx.builder.ty_of(operand);
    if sema.pool.is_error(operand_ty) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if !is_error_union(sema, operand_ty) {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            format!(
                "try requires an error union operand, found '{}'",
                sema.pool.display(operand_ty)
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if !is_error_union(sema, fcx.return_type) {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            format!(
                "try requires an error union return type on the enclosing function, found '{}'",
                sema.pool.display(fcx.return_type)
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let source = sema.pool.error_union_view(operand_ty);
    let target = sema.pool.error_union_view(fcx.return_type);
    let source_members = sema.pool.error_set_view(source.error_set).members;
    let target_members = sema.pool.error_set_view(target.error_set).members;
    let target_inferred = sema.pool.kind(fcx.return_type) == TypeKind::InferredErrorUnion;
    if target_inferred {
        super::error_inference::note_dependency(sema, fcx, operand);
    }
    let missing: Vec<TypeId> = source_members
        .iter()
        .copied()
        .filter(|member| !target_inferred && !target_members.contains(member))
        .collect();
    if !missing.is_empty() {
        let members = missing
            .iter()
            .map(|member| format!("'{}'", sema.pool.display(*member)))
            .collect::<Vec<_>>()
            .join(", ");
        sema.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            format!(
                "cannot propagate '{}' through '{}': missing error {} {}",
                sema.pool.display(operand_ty),
                sema.pool.display(fcx.return_type),
                if missing.len() == 1 {
                    "member"
                } else {
                    "members"
                },
                members
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let success_name = sema
        .pool
        .intern_str(&format!("__ryo_try_success_{}", r.index()));
    let error_name = sema
        .pool
        .intern_str(&format!("__ryo_try_error_{}", r.index()));
    let success_id = (source.success != sema.pool.void())
        .then(|| fcx.insert_temp(success_name, source.success, scope.id, span));
    let error_id = fcx.insert_temp(error_name, source.error_set, scope.id, span);
    let success_bindings = if let Some(id) = success_id {
        vec![MatchBinding {
            field_index: 0,
            id,
            ty: source.success,
        }]
    } else {
        Vec::new()
    };
    let error_bindings = [MatchBinding {
        field_index: 0,
        id: error_id,
        ty: source.error_set,
    }];
    let success = if let Some(id) = success_id {
        fcx.builder.var(id, source.success, span)
    } else {
        fcx.builder.int_const(0, source.success, span)
    };
    let error = fcx.builder.var(error_id, source.error_set, span);
    let returned = coerce_to_error_union(sema, fcx, error, fcx.return_type, span);
    let early_return = fcx
        .builder
        .unary(TirTag::Return, sema.pool.void(), returned, span);
    let error_body = [early_return];
    let ok_arm = TypedMatchArm {
        span,
        discriminant: Discriminant::Variant(0),
        bindings: &success_bindings,
        guards: &[],
        body: TypedMatchBody::Expr(success),
    };
    let err_arm = TypedMatchArm {
        span,
        discriminant: Discriminant::Variant(1),
        bindings: &error_bindings,
        guards: &[],
        body: TypedMatchBody::Stmts(&error_body),
    };
    super::match_::emit_error_union_dispatch(
        fcx,
        sema.pool,
        operand,
        source.success,
        ok_arm,
        err_arm,
        span,
    )
}

pub(super) fn direct_use_diag(
    sema: &Sema<'_>,
    span: Span,
    code: DiagCode,
    ty: TypeId,
    action: &str,
) -> Diag {
    Diag::error(
        span,
        code,
        format!(
            "cannot {action} error union '{}' directly; use `try` or `catch` to unwrap it",
            sema.pool.display(ty)
        ),
    )
}

pub(super) fn direct_error_message_diag(sema: &Sema<'_>, span: Span, ty: TypeId) -> Diag {
    Diag::error(
        span,
        DiagCode::TypeMismatch,
        format!(
            "cannot call a method on error union '{}' directly",
            sema.pool.display(ty)
        ),
    )
    .with_help("use an indented `catch as err:` handler that calls `err.message()` to catch and bind the error")
}

pub(super) fn reject_direct_use(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    ty: TypeId,
    span: Span,
    code: DiagCode,
    action: &str,
) -> Option<TirRef> {
    if !is_error_union(sema, ty) {
        return None;
    }
    sema.sink
        .emit(direct_use_diag(sema, span, code, ty, action));
    Some(fcx.builder.unreachable(sema.pool.error_type(), span))
}

pub(super) fn analyze_error_construct(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    analyze_error_construct_with_skips(sema, fcx, scope, r, span, context, None)
}

pub(super) fn analyze_error_construct_with_skips(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
    diagnosed: Option<std::collections::HashSet<usize>>,
) -> TirRef {
    let candidate = super::expr::candidates::resolve_error(sema, fcx, scope, r);
    analyze_error_candidate_with_skips(sema, fcx, scope, r, span, context, candidate, diagnosed)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn analyze_error_candidate_with_skips(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
    candidate: Candidate,
    diagnosed: Option<std::collections::HashSet<usize>>,
) -> TirRef {
    match candidate {
        Candidate::Error(error) => {
            analyze_resolved_error_construct(sema, fcx, scope, span, context, error, diagnosed)
        }
        Candidate::Call => {
            let (name, _, _, view) = fcx.uir().error_construct_view(r);
            let args: Vec<_> = view.fields().map(|(_, value)| value).collect();
            let words: Vec<_> = args.iter().map(|arg| arg.raw()).collect();
            let view = CallView {
                name,
                args: ExtraList::new(&words),
            };
            check_call(sema, fcx, scope, &view, span, context)
        }
        Candidate::Variable(name) => super::expr::resolve_var_read(sema, fcx, scope, name, span),
        Candidate::Recovery { analyze_args } => {
            if analyze_args {
                let values: Vec<_> = fcx
                    .uir()
                    .error_construct_view(r)
                    .3
                    .fields()
                    .map(|(_, value)| value)
                    .collect();
                for value in values {
                    analyze_expr_with(sema, fcx, scope, value, NeverMode::Reject, context.child());
                }
            }
            fcx.builder.unreachable(sema.pool.error_type(), span)
        }
        Candidate::Enum(_) | Candidate::Method { .. } => {
            unreachable!("unqualified candidates do not use qualified fallbacks")
        }
    }
}

pub(super) fn analyze_resolved_error_construct(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    span: Span,
    context: SemaExprContext,
    error: ResolvedErrorConstruct,
    diagnosed: Option<std::collections::HashSet<usize>>,
) -> TirRef {
    let view = error;
    let name = view.name;
    let family_root = view.family_root;
    let family_member = view.family_member;
    let ty = view.ty;
    let shadowed = view.shadowed;
    if let Some((bound_name, bound)) = shadowed {
        let binding_id = scope
            .lookup_full(bound_name)
            .expect("shadowed error constructor binding must remain in scope")
            .id;
        if !view.form.positional && view.fields().count() == 0 {
            if let Some(member) = family_member {
                let object = fcx.builder.var(binding_id, bound, span);
                return super::expr::analyze_value_field_access(sema, fcx, object, member, span);
            }
            return fcx.builder.var(binding_id, bound, span);
        }
        for (_, value) in view.fields() {
            analyze_expr_with(sema, fcx, scope, value, NeverMode::Reject, context.child());
        }
        sema.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            format!(
                "'{}' is a bound value, not an error constructor or callable value",
                sema.pool.str(bound_name)
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if family_root.is_some() && sema.pool.is_error(ty) {
        if let (Some(root), Some(member)) = (family_root, family_member)
            && !sema.error_types.contains_key(&name)
        {
            let prefix = format!("{}.", sema.pool.str(root));
            let available = sema
                .error_family_member_decls
                .get(&root)
                .map(|members| {
                    members
                        .iter()
                        .map(|&decl| {
                            let qualified = sema.pool.str(sema.declaration_name(decl));
                            format!("'{}'", &qualified[prefix.len()..])
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            for (_, value) in view.fields() {
                analyze_expr_with(sema, fcx, scope, value, NeverMode::Reject, context.child());
            }
            sema.sink.emit(Diag::error(
                span,
                DiagCode::UnknownVariant,
                format!(
                    "error family '{}' has no member '{}' (members: {available})",
                    sema.pool.str(root),
                    sema.pool.str(member),
                ),
            ));
        } else if let (Some(root), None) = (family_root, family_member) {
            for (_, value) in view.fields() {
                analyze_expr_with(sema, fcx, scope, value, NeverMode::Reject, context.child());
            }
            if root == name {
                let example = sema
                    .error_family_member_decls
                    .get(&root)
                    .and_then(|members| members.first())
                    .map(|&decl| sema.pool.str(sema.declaration_name(decl)))
                    .unwrap_or("Family.Member")
                    .to_string();
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::TypeMismatch,
                    format!(
                        "error family '{}' is an error-set alias, not a value or constructor; construct a member as {example}",
                        sema.pool.str(root),
                    ),
                ));
            } else {
                let suffix = format!(".{}", sema.pool.str(name));
                let mut owners: Vec<_> = sema
                    .error_family_member_decls
                    .iter()
                    .filter(|(_, members)| {
                        members.iter().any(|&decl| {
                            sema.pool
                                .str(sema.declaration_name(decl))
                                .ends_with(&suffix)
                        })
                    })
                    .map(|(&family, _)| family)
                    .collect();
                owners.sort_by(|&a, &b| sema.pool.str(a).cmp(sema.pool.str(b)));
                let qualifications = owners
                    .iter()
                    .map(|family| format!("{}.{}", sema.pool.str(*family), sema.pool.str(name)))
                    .collect::<Vec<_>>()
                    .join(" or ");
                let code = if !view.form.positional && view.fields().count() == 0 {
                    DiagCode::UndefinedVariable
                } else {
                    DiagCode::UndefinedFunction
                };
                sema.sink.emit(Diag::error(
                    span,
                    code,
                    format!(
                        "error family member '{}' must be qualified; construct it as {qualifications}",
                        sema.pool.str(name),
                    ),
                ));
            }
        }
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if sema.pool.is_error(ty) {
        for (_, value) in view.fields() {
            analyze_expr_with(sema, fcx, scope, value, NeverMode::Reject, context.child());
        }
        sema.sink.emit(Diag::error(
            span,
            DiagCode::NamedArgInParens,
            "named arguments are not supported in ordinary function calls",
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if is_rejected_error_declaration(sema, name) || sema.pool.kind(ty) != TypeKind::DeclaredError {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let (error_name, kind, fields) = {
        let errors = sema.pool.enum_view(ty);
        let variant = errors
            .variants()
            .next()
            .expect("declared errors have one variant");
        (errors.name(), variant.kind, variant.fields.to_vec())
    };
    if kind == VariantKind::Unit {
        if view.form.positional || view.fields().count() != 0 {
            sema.sink.emit(Diag::error(
                span,
                DiagCode::UnitVariantConstructed,
                format!(
                    "'{}' is a unit error — construct it as {}",
                    sema.pool.str(error_name),
                    sema.pool.str(error_name)
                ),
            ));
            return fcx.builder.unreachable(sema.pool.error_type(), span);
        }
        return fcx.builder.enum_lit(ty, 0, false, &[], span);
    }

    let mut by_index: Vec<Option<TirRef>> = vec![None; fields.len()];
    let mut field_errored = false;
    for (field_position, (selector, value_ref)) in view.fields().enumerate() {
        let skip = diagnosed
            .as_ref()
            .is_some_and(|fields| fields.contains(&field_position));
        let value = analyze_expr_with(
            sema,
            fcx,
            scope,
            value_ref,
            NeverMode::Reject,
            context.child(),
        );
        let field = if view.form.positional {
            fields.get(selector as usize)
        } else {
            let field_name = StringId::from_raw(selector);
            fields.iter().find(|field| field.name == field_name)
        };
        let Some(field) = field else {
            field_errored = true;
            let message = if view.form.positional {
                format!(
                    "'{}' takes {} positional argument{}; found an extra argument",
                    sema.pool.str(error_name),
                    fields.len(),
                    if fields.len() == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "error '{}' has no field '{}'",
                    sema.pool.str(error_name),
                    sema.pool.str(StringId::from_raw(selector))
                )
            };
            if !skip {
                sema.sink
                    .emit(Diag::error(span, DiagCode::UnknownVariantField, message));
            }
            continue;
        };
        let index = field.idx as usize;
        if by_index[index].is_some() {
            field_errored = true;
            if !skip {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(value_ref),
                    DiagCode::DuplicateVariantField,
                    format!(
                        "field '{}' is specified more than once in error '{}'",
                        sema.pool.str(field.name),
                        sema.pool.str(error_name)
                    ),
                ));
            }
            continue;
        }
        let actual = fcx.builder.ty_of(value);
        let mismatched = !sema.pool.compatible(actual, field.ty);
        if !skip && mismatched {
            sema.sink.emit(Diag::error(
                fcx.uir().span(value_ref),
                DiagCode::TypeMismatch,
                format!(
                    "field '{}' of error '{}': expected '{}', found '{}'",
                    sema.pool.str(field.name),
                    sema.pool.str(error_name),
                    sema.pool.display(field.ty),
                    sema.pool.display(actual)
                ),
            ));
        }
        by_index[index] = Some(if mismatched {
            fcx.builder
                .unreachable(sema.pool.error_type(), fcx.uir().span(value_ref))
        } else {
            value
        });
    }

    let missing: Vec<_> = fields
        .iter()
        .zip(&by_index)
        .filter(|(_, value)| value.is_none())
        .map(|(field, _)| format!("'{}'", sema.pool.str(field.name)))
        .collect();
    if !missing.is_empty() && !field_errored {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::MissingVariantFields,
            format!(
                "missing field(s) {} in error '{}' construction",
                missing.join(", "),
                sema.pool.str(error_name)
            ),
        ));
    }

    let error_ty = sema.pool.error_type();
    let args: Vec<_> = by_index
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            (
                index as u32,
                value.unwrap_or_else(|| fcx.builder.unreachable(error_ty, span)),
            )
        })
        .collect();
    fcx.builder
        .enum_lit(ty, 0, view.form.positional, &args, span)
}

pub(super) fn coerce_to_error_union(
    sema: &mut Sema,
    fcx: &mut FuncCtx,
    operand: TirRef,
    target: TypeId,
    span: Span,
) -> TirRef {
    let actual = fcx.builder.ty_of(operand);
    if actual == target || sema.pool.is_error(actual) || sema.pool.is_never(actual) {
        return operand;
    }
    debug_assert!(is_error_union(sema, target));
    let target_view = sema.pool.error_union_view(target);
    let target_members = sema.pool.error_set_view(target_view.error_set).members;
    let target_inferred = sema.pool.kind(target) == TypeKind::InferredErrorUnion;
    let subset = |members: &[TypeId]| {
        target_inferred || members.iter().all(|member| target_members.contains(member))
    };

    let allowed = match sema.pool.kind(actual) {
        TypeKind::DeclaredError | TypeKind::ErrorSet => {
            let members = sema.pool.error_set_view(actual).members;
            subset(&members)
        }
        TypeKind::ErrorUnion | TypeKind::InferredErrorUnion => {
            let source = sema.pool.error_union_view(actual);
            let success_matches = sema.pool.compatible(source.success, target_view.success);
            let members = sema.pool.error_set_view(source.error_set).members;
            success_matches && subset(&members)
        }
        _ => sema.pool.compatible(actual, target_view.success),
    };
    if allowed {
        if target_inferred {
            match sema.pool.kind(actual) {
                TypeKind::DeclaredError | TypeKind::ErrorSet => {
                    super::error_inference::record_error_set(sema, fcx.decl, actual);
                }
                TypeKind::ErrorUnion | TypeKind::InferredErrorUnion => {
                    let error_set = sema.pool.error_union_view(actual).error_set;
                    super::error_inference::record_error_set(sema, fcx.decl, error_set);
                }
                _ => {}
            }
            super::error_inference::note_dependency(sema, fcx, operand);
        }
        let coercion = fcx.builder.error_union_coerce(operand, target, span);
        if target_inferred {
            super::error_inference::defer_coercion(sema, fcx.decl, coercion);
        }
        return coercion;
    }

    sema.sink.emit(Diag::error(
        span,
        DiagCode::TypeMismatch,
        format!(
            "cannot coerce '{}' to '{}': success types must match and the source error set must be a subset of the destination",
            sema.pool.display(actual),
            sema.pool.display(target)
        ),
    ));
    operand
}

pub(super) fn analyze_bare_qualified_error(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    root: StringId,
    member: StringId,
    span: Span,
    context: SemaExprContext,
) -> Option<TirRef> {
    let candidate =
        super::expr::candidates::resolve_bare_qualified_error(sema, scope, root, member, span)?;
    Some(match candidate {
        Candidate::Error(error) => {
            analyze_resolved_error_construct(sema, fcx, scope, span, context, error, None)
        }
        Candidate::Recovery { .. } => fcx.builder.unreachable(sema.pool.error_type(), span),
        Candidate::Enum(_)
        | Candidate::Method { .. }
        | Candidate::Call
        | Candidate::Variable(_) => {
            unreachable!("qualified bare candidate")
        }
    })
}
