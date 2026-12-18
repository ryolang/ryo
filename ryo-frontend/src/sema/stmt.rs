//! Statement analysis — split from `mod.rs`; see module docs there.

use super::expr::{checkpoint, rollback_to};
use super::{
    ConstInt, FuncCtx, NeverMode, Scope, Sema, SemaExprContext, analyze_expr_with,
    analyze_stmt_machine, analyze_struct_lit_with_target_and_context, check_reserved_name,
    const_eval_int, is_generic_expr_tag, with_struct_shape_notes,
};
use ryo_core::ast::CompoundOp;
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::tir::{TirRef, TirTag};
use ryo_core::types::{StringId, TypeId};
use ryo_core::uir::{InstData, InstRef, InstTag, Span, VarDeclView};
use std::collections::HashMap;

pub(crate) fn analyze_stmt(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
) -> TirRef {
    analyze_stmt_with_context(sema, fcx, scope, r, SemaExprContext::root())
}

pub(crate) fn analyze_stmt_with_context(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    context: SemaExprContext,
) -> TirRef {
    let root_checkpoint = (context.depth == 0).then(|| checkpoint(fcx));
    let result = analyze_stmt_with_context_inner(sema, fcx, scope, r, context);
    if let Some(checkpoint) = root_checkpoint {
        rollback_to(sema, fcx, checkpoint);
    }
    result
}

#[allow(clippy::too_many_lines)]
fn analyze_stmt_with_context_inner(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    context: SemaExprContext,
) -> TirRef {
    let inst = fcx.uir().inst(r);
    let span = fcx.uir().span(r);
    let nested_statement = matches!(
        inst.tag,
        InstTag::IfStmt | InstTag::WhileLoop | InstTag::ForRange
    );
    let generic_condition = match inst.tag {
        InstTag::IfStmt => {
            let cond = fcx.uir().if_stmt_view(r).cond;
            is_generic_expr_tag(fcx.uir().inst(cond).tag)
        }
        InstTag::WhileLoop => {
            let cond = fcx.uir().while_loop_view(r).cond;
            is_generic_expr_tag(fcx.uir().inst(cond).tag)
        }
        InstTag::ForRange => {
            let view = fcx.uir().for_range_view(r);
            is_generic_expr_tag(fcx.uir().inst(view.start).tag)
                || is_generic_expr_tag(fcx.uir().inst(view.end).tag)
        }
        _ => false,
    };
    if nested_statement
        && (context.depth >= context.limit
            || (generic_condition && context.depth.saturating_add(1) >= context.limit))
    {
        return analyze_stmt_machine(sema, fcx, scope, r, context);
    }
    match inst.tag {
        InstTag::VarDecl => {
            let view = fcx.uir().var_decl_view(r);
            let annotated = view.type_expr.map(|id| sema.resolve_type_expr(id, false));
            let mut init_tir = if let Some(target) = annotated
                && fcx.uir().inst(view.initializer).tag == InstTag::StructLit
            {
                analyze_struct_lit_with_target_and_context(
                    sema,
                    fcx,
                    scope,
                    view.initializer,
                    target,
                    context.child(),
                )
            } else {
                analyze_expr_with(
                    sema,
                    fcx,
                    scope,
                    view.initializer,
                    NeverMode::Allow,
                    context.child(),
                )
            };
            let mut inferred = fcx.builder.ty_of(init_tir);
            // Reject void/never RHS and recover with the error
            // sentinel so downstream uses don't cascade.
            inferred = if check_bindable_value(
                sema,
                view.name,
                inferred,
                fcx.uir().span(view.initializer),
            ) {
                sema.pool.error_type()
            } else {
                inferred
            };
            if let Some(target) = annotated
                && super::errors::is_error_union(sema, target)
            {
                init_tir = super::errors::coerce_to_error_union(
                    sema,
                    fcx,
                    init_tir,
                    target,
                    fcx.uir().span(view.initializer),
                );
                inferred = fcx.builder.ty_of(init_tir);
            }
            let resolved = resolve_var_decl_type(&view, annotated, inferred, sema, fcx);

            let (id, binding_ty) = if scope.contains_in_current(view.name) {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::DuplicateDeclaration,
                    format!(
                        "'{}' is already declared in this scope",
                        sema.pool.str(view.name),
                    ),
                ));
                let id = fcx.register_binding(
                    view.name,
                    resolved,
                    ryo_core::tir::BindingKind::Local {
                        mutable: view.mutable,
                        borrowed: false,
                    },
                    scope.id,
                    span,
                );
                (id, resolved)
            } else if check_reserved_name(
                sema,
                view.name,
                span,
                "is a reserved builtin and cannot be redefined",
            ) {
                let error_ty = sema.pool.error_type();
                let id = scope.insert_binding(fcx, view.name, error_ty, view.mutable, false, span);
                (id, error_ty)
            } else {
                (
                    scope.insert_binding(fcx, view.name, resolved, view.mutable, false, span),
                    resolved,
                )
            };
            fcx.builder
                .var_decl(id, view.mutable, binding_ty, init_tir, span)
        }
        InstTag::Return => {
            let operand = match inst.data {
                InstData::UnOp(o) => o,
                _ => unreachable!("Return must carry InstData::UnOp"),
            };
            let mut val_tir = if fcx.uir().inst(operand).tag == InstTag::StructLit {
                analyze_struct_lit_with_target_and_context(
                    sema,
                    fcx,
                    scope,
                    operand,
                    fcx.return_type,
                    context.child(),
                )
            } else {
                analyze_expr_with(
                    sema,
                    fcx,
                    scope,
                    operand,
                    NeverMode::Reject,
                    context.child(),
                )
            };
            let actual = fcx.builder.ty_of(val_tir);
            if super::errors::is_error_union(sema, fcx.return_type) {
                val_tir =
                    super::errors::coerce_to_error_union(sema, fcx, val_tir, fcx.return_type, span);
                if !sema
                    .pool
                    .compatible(fcx.builder.ty_of(val_tir), fcx.return_type)
                {
                    val_tir = fcx.builder.unreachable(sema.pool.error_type(), span);
                }
            } else if fcx.return_type == sema.pool.void() {
                if !sema.pool.is_error(actual) {
                    sema.sink.emit(Diag::error(
                        span,
                        DiagCode::TypeMismatch,
                        format!(
                            "cannot return a value from a function with return type 'void' (got '{}')",
                            sema.pool.display(actual),
                        ),
                    ));
                    val_tir = fcx.builder.unreachable(sema.pool.error_type(), span);
                }
            } else if !sema.pool.compatible(actual, fcx.return_type) {
                sema.sink.emit(with_struct_shape_notes(
                    Diag::error(
                        span,
                        DiagCode::TypeMismatch,
                        format!(
                            "return type mismatch: function expects '{}', got '{}'",
                            sema.pool.display(fcx.return_type),
                            sema.pool.display(actual),
                        ),
                    ),
                    sema.pool,
                    fcx.return_type,
                    actual,
                ));
                val_tir = fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            fcx.builder
                .unary(TirTag::Return, sema.pool.void(), val_tir, span)
        }
        InstTag::ReturnVoid => {
            if super::errors::is_error_union(sema, fcx.return_type)
                && sema.pool.error_union_view(fcx.return_type).success == sema.pool.void()
            {
                let value = fcx.builder.int_const(0, sema.pool.void(), span);
                let wrapped =
                    super::errors::coerce_to_error_union(sema, fcx, value, fcx.return_type, span);
                return fcx
                    .builder
                    .unary(TirTag::Return, sema.pool.void(), wrapped, span);
            }
            if fcx.return_type != sema.pool.void() && !sema.pool.is_error(fcx.return_type) {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::TypeMismatch,
                    format!(
                        "missing return value: function expects '{}'",
                        sema.pool.display(fcx.return_type),
                    ),
                ));
            }
            fcx.builder.return_void(sema.pool.void(), span)
        }
        InstTag::Unreachable => {
            // Parser-recovery sentinel (R10): the parse diagnostic was
            // already emitted. Lower to the TIR error sentinel so
            // flow analysis (e.g. the E0036 missing-return check)
            // suppresses cascading diagnostics for the broken body.
            fcx.builder.unreachable(sema.pool.error_type(), span)
        }
        InstTag::ExprStmt => {
            let operand = match inst.data {
                InstData::UnOp(o) => o,
                _ => unreachable!("ExprStmt must carry InstData::UnOp"),
            };
            // The one position where a `never` value is legal: a bare
            // `panic(...)` statement diverges by design.
            let val_tir =
                analyze_expr_with(sema, fcx, scope, operand, NeverMode::Allow, context.child());
            fcx.builder
                .unary(TirTag::ExprStmt, sema.pool.void(), val_tir, span)
        }
        InstTag::IfStmt => analyze_if_stmt(sema, fcx, scope, r, context),
        InstTag::AssignOrDecl => {
            let view = fcx.uir().assign_or_decl_view(r);
            let mut value_tir = if let Some(binding) = scope.lookup_full(view.name)
                && binding.mutable
                && fcx.uir().inst(view.value).tag == InstTag::StructLit
            {
                analyze_struct_lit_with_target_and_context(
                    sema,
                    fcx,
                    scope,
                    view.value,
                    binding.ty,
                    context.child(),
                )
            } else {
                analyze_expr_with(
                    sema,
                    fcx,
                    scope,
                    view.value,
                    NeverMode::Allow,
                    context.child(),
                )
            };
            let value_ty = fcx.builder.ty_of(value_tir);

            match scope.lookup_full(view.name) {
                Some(binding) if binding.mutable => {
                    let existing_ty = binding.ty;
                    if check_bindable_value(sema, view.name, value_ty, fcx.uir().span(view.value)) {
                        return fcx.builder.unreachable(sema.pool.error_type(), span);
                    }
                    if super::errors::is_error_union(sema, existing_ty) {
                        value_tir = super::errors::coerce_to_error_union(
                            sema,
                            fcx,
                            value_tir,
                            existing_ty,
                            fcx.uir().span(view.value),
                        );
                    } else if !sema.pool.is_error(value_ty)
                        && !sema.pool.is_error(existing_ty)
                        && !sema.pool.compatible(existing_ty, value_ty)
                    {
                        sema.sink.emit(Diag::error(
                            fcx.uir().span(view.value),
                            DiagCode::TypeMismatch,
                            format!(
                                "type mismatch: '{}' is '{}', got '{}'",
                                sema.pool.str(view.name),
                                sema.pool.display(existing_ty),
                                sema.pool.display(value_ty),
                            ),
                        ));
                    }
                    fcx.builder.assign(binding.id, existing_ty, value_tir, span)
                }
                Some(_) => {
                    sema.sink.emit(Diag::error(
                        span,
                        DiagCode::ImmutableAssign,
                        format!(
                            "cannot assign to immutable variable '{}'",
                            sema.pool.str(view.name),
                        ),
                    ));
                    fcx.builder.unreachable(sema.pool.error_type(), span)
                }
                None => {
                    let resolved_ty = if check_bindable_value(
                        sema,
                        view.name,
                        value_ty,
                        fcx.uir().span(view.value),
                    ) {
                        sema.pool.error_type()
                    } else {
                        value_ty
                    };

                    let (id, binding_ty) = if check_reserved_name(
                        sema,
                        view.name,
                        span,
                        "is a reserved builtin and cannot be redefined",
                    ) {
                        let error_ty = sema.pool.error_type();
                        let id = scope.insert_binding(fcx, view.name, error_ty, false, false, span);
                        (id, error_ty)
                    } else {
                        (
                            scope.insert_binding(fcx, view.name, resolved_ty, false, false, span),
                            resolved_ty,
                        )
                    };
                    fcx.builder.var_decl(id, false, binding_ty, value_tir, span)
                }
            }
        }
        InstTag::CompoundAssign => analyze_compound_assign(sema, fcx, scope, r, span, context),
        InstTag::FieldAssign => analyze_field_assign(sema, fcx, scope, r, span, context),
        InstTag::CompoundFieldAssign => {
            analyze_compound_field_assign(sema, fcx, scope, r, span, context)
        }
        InstTag::Destructure => analyze_destructure(sema, fcx, scope, r, span, context),
        InstTag::WhileLoop => {
            let view = fcx.uir().while_loop_view(r);
            let cond_tir = analyze_expr_with(
                sema,
                fcx,
                scope,
                view.cond,
                NeverMode::Reject,
                context.child(),
            );
            check_condition_bool(sema, fcx, cond_tir, view.cond);

            fcx.loop_depth += 1;
            let body_tirs = analyze_block_iter_with_context(
                sema,
                fcx,
                scope,
                view.body.into_iter(),
                context.child(),
            );
            fcx.loop_depth -= 1;

            finish_while_loop(sema, fcx, r, cond_tir, &body_tirs)
        }
        InstTag::ForRange => {
            let view = fcx.uir().for_range_view(r);
            let start_tir = analyze_expr_with(
                sema,
                fcx,
                scope,
                view.start,
                NeverMode::Reject,
                context.child(),
            );
            let end_tir = analyze_expr_with(
                sema,
                fcx,
                scope,
                view.end,
                NeverMode::Reject,
                context.child(),
            );
            check_range_args(sema, fcx, view.start, start_tir, view.end, end_tir);

            let int_ty = sema.pool.int();
            fcx.loop_depth += 1;
            let is_reserved = check_reserved_name(
                sema,
                view.var_name,
                span,
                "is a reserved builtin and cannot be redefined",
            );
            let error_ty = sema.pool.error_type();
            let mut loop_id = None;
            let body_tirs = analyze_block_seeded_iter(
                sema,
                fcx,
                scope,
                view.body.into_iter(),
                context.child(),
                |fcx, child_scope| {
                    loop_id = Some(if is_reserved {
                        child_scope.insert_binding(fcx, view.var_name, error_ty, false, false, span)
                    } else {
                        child_scope.insert_dead_store_binding(
                            fcx,
                            view.var_name,
                            int_ty,
                            false,
                            false,
                            span,
                        )
                    });
                },
            );
            fcx.loop_depth -= 1;

            finish_for_range(
                sema,
                fcx,
                r,
                loop_id.expect("loop binding seeded"),
                start_tir,
                end_tir,
                &body_tirs,
            )
        }
        InstTag::Break => {
            // break outside a loop is a compile error (spec §3, Control Flow)
            if fcx.loop_depth == 0 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::BreakOutsideLoop,
                    "'break' can only be used inside a loop".to_string(),
                ));
            }
            fcx.builder.break_stmt(sema.pool.void(), span)
        }
        InstTag::Continue => {
            // continue outside a loop is a compile error (spec §3, Control Flow)
            if fcx.loop_depth == 0 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ContinueOutsideLoop,
                    "'continue' can only be used inside a loop".to_string(),
                ));
            }
            fcx.builder.continue_stmt(sema.pool.void(), span)
        }
        // UIR trusted-producer contract (see the `uir.rs` module
        // header): astgen is the only producer, so a non-statement tag
        // reaching `analyze_stmt` is a compiler bug, not user input.
        other => unreachable!(
            "analyze_stmt: instruction at %{} is not a statement (tag={:?})",
            r.index(),
            other
        ),
    }
}

pub(crate) fn finish_while_loop(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    r: InstRef,
    cond_tir: TirRef,
    body_tirs: &[TirRef],
) -> TirRef {
    fcx.builder
        .while_loop(cond_tir, body_tirs, sema.pool.void(), fcx.uir().span(r))
}

pub(crate) fn check_range_args(
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
    start: InstRef,
    start_tir: TirRef,
    end: InstRef,
    end_tir: TirRef,
) {
    let start_ty = fcx.builder.ty_of(start_tir);
    let end_ty = fcx.builder.ty_of(end_tir);
    if !sema.pool.is_error(start_ty) && start_ty != sema.pool.int() {
        sema.sink.emit(Diag::error(
            fcx.uir().span(start),
            DiagCode::RangeArgType,
            format!(
                "range() start must be 'int', got '{}'",
                sema.pool.display(start_ty),
            ),
        ));
    }
    if !sema.pool.is_error(end_ty) && end_ty != sema.pool.int() {
        sema.sink.emit(Diag::error(
            fcx.uir().span(end),
            DiagCode::RangeArgType,
            format!(
                "range() end must be 'int', got '{}'",
                sema.pool.display(end_ty),
            ),
        ));
    }
}

pub(crate) fn finish_for_range(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    r: InstRef,
    id: ryo_core::tir::BindingId,
    start_tir: TirRef,
    end_tir: TirRef,
    body_tirs: &[TirRef],
) -> TirRef {
    fcx.builder.for_range(
        id,
        start_tir,
        end_tir,
        body_tirs,
        sema.pool.void(),
        fcx.uir().span(r),
    )
}

fn analyze_if_stmt(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    context: SemaExprContext,
) -> TirRef {
    let view = fcx.uir().if_stmt_view(r);
    let cond_tir = analyze_expr_with(
        sema,
        fcx,
        scope,
        view.cond,
        NeverMode::Reject,
        context.child(),
    );
    check_condition_bool(sema, fcx, cond_tir, view.cond);

    let then_tirs = analyze_block_iter_with_context(
        sema,
        fcx,
        scope,
        view.then_stmts.into_iter(),
        context.child(),
    );
    let mut elif_tirs = Vec::with_capacity(view.elif_branches.len());
    for elif in view.elif_branches {
        let elif_cond_tir = analyze_expr_with(
            sema,
            fcx,
            scope,
            elif.cond,
            NeverMode::Reject,
            context.child(),
        );
        check_condition_bool(sema, fcx, elif_cond_tir, elif.cond);
        let elif_body_tirs = analyze_block_iter_with_context(
            sema,
            fcx,
            scope,
            elif.body.into_iter(),
            context.child(),
        );
        elif_tirs.push((elif_cond_tir, elif_body_tirs));
    }
    let else_tirs = view.else_stmts.map(|stmts| {
        analyze_block_iter_with_context(sema, fcx, scope, stmts.into_iter(), context.child())
    });
    finish_if_stmt(
        sema,
        fcx,
        r,
        cond_tir,
        &then_tirs,
        &elif_tirs,
        else_tirs.as_deref(),
    )
}

pub(crate) fn finish_if_stmt(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    r: InstRef,
    cond_tir: TirRef,
    then_tirs: &[TirRef],
    elif_tirs: &[(TirRef, Vec<TirRef>)],
    else_tirs: Option<&[TirRef]>,
) -> TirRef {
    fcx.builder.if_stmt(
        cond_tir,
        then_tirs,
        elif_tirs,
        else_tirs,
        sema.pool.void(),
        fcx.uir().span(r),
    )
}

/// Analyze a block with a nested lookup frame that shares the enclosing
/// structural scope ID for TIR storage.
pub(crate) fn analyze_block_with_context_in_scope(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    stmts: &[InstRef],
    context: SemaExprContext,
) -> Vec<TirRef> {
    analyze_block_seeded_iter_with_id(
        sema,
        fcx,
        scope,
        stmts.iter().copied(),
        context,
        Some(scope.id),
        |_, _| {},
    )
}

fn analyze_block_iter_with_context(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    stmts: impl ExactSizeIterator<Item = InstRef>,
    context: SemaExprContext,
) -> Vec<TirRef> {
    analyze_block_seeded_iter(sema, fcx, scope, stmts, context, |_, _| {})
}

/// The final field name of a field-assign target chain, for
/// diagnostics (M9). The parser only produces `FieldAccess`-topped
/// chains.
fn field_assign_target_name(fcx: &FuncCtx, target: InstRef) -> StringId {
    match fcx.uir().inst(target).data {
        InstData::FieldAccess { field, .. } => field,
        _ => unreachable!("field-assign target must be a FieldAccess chain"),
    }
}

/// Compound assignment (`+=`, `-=`, etc.) to a mutable variable:
/// same operator-vs-type rules as the binary ops, plus the
/// constant-zero-divisor rejection shared with bare `/` and `%`.
fn analyze_compound_assign(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    let view = fcx.uir().compound_assign_view(r);
    let value_tir = analyze_expr_with(
        sema,
        fcx,
        scope,
        view.value,
        NeverMode::Allow,
        context.child(),
    );
    let value_ty = fcx.builder.ty_of(value_tir);

    let (id, existing_ty, is_mutable) = match scope.lookup_full(view.name) {
        Some(binding) => (binding.id, binding.ty, binding.mutable),
        None => {
            sema.sink.emit(Diag::error(
                span,
                DiagCode::UndefinedAssignTarget,
                format!(
                    "cannot use compound assignment on undeclared variable '{}'",
                    sema.pool.str(view.name),
                ),
            ));
            return fcx.builder.unreachable(sema.pool.error_type(), span);
        }
    };

    if !is_mutable {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ImmutableAssign,
            format!(
                "cannot assign to immutable variable '{}'",
                sema.pool.str(view.name),
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if existing_ty == sema.pool.error_type() {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let op = view.op;
    let is_int = existing_ty == sema.pool.int();
    let is_float = existing_ty == sema.pool.float();

    if check_bindable_value(sema, view.name, value_ty, fcx.uir().span(view.value)) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if op == CompoundOp::Mod && is_float {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::FloatModulo,
            "operator '%=' is not defined for 'float'".to_string(),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if !is_int && !is_float {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::UnsupportedOperator,
            format!(
                "compound assignment is not defined for '{}'",
                sema.pool.display(existing_ty),
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if !sema.pool.is_error(value_ty)
        && !sema.pool.is_error(existing_ty)
        && !sema.pool.compatible(existing_ty, value_ty)
    {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.value),
            DiagCode::TypeMismatch,
            format!(
                "type mismatch in compound assignment: '{}' is '{}', got '{}'",
                sema.pool.str(view.name),
                sema.pool.display(existing_ty),
                sema.pool.display(value_ty),
            ),
        ));
    }

    // Same constant-zero-divisor rule as binary `x / 0`:
    // always panics at runtime, so reject it here.
    if matches!(op, CompoundOp::Div | CompoundOp::Mod)
        && is_int
        && matches!(const_eval_int(&fcx.uir(), view.value), ConstInt::Value(0))
    {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::DivisionByZero,
            if op == CompoundOp::Div {
                "division by zero".to_string()
            } else {
                "modulo by zero".to_string()
            },
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    fcx.builder
        .compound_assign(id, view.op, existing_ty, value_tir, span)
}

/// Field-path assignment `p.x = v` (M9).
fn analyze_field_assign(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    let view = fcx.uir().field_assign_view(r);
    let field_name = field_assign_target_name(fcx, view.target);
    let Some((target_tir, field_ty)) = check_field_chain(sema, fcx, scope, view.target, context)
    else {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    };
    let mut value_tir = if fcx.uir().inst(view.value).tag == InstTag::StructLit {
        analyze_struct_lit_with_target_and_context(
            sema,
            fcx,
            scope,
            view.value,
            field_ty,
            context.child(),
        )
    } else {
        analyze_expr_with(
            sema,
            fcx,
            scope,
            view.value,
            NeverMode::Allow,
            context.child(),
        )
    };
    let value_ty = fcx.builder.ty_of(value_tir);
    if check_bindable_value(sema, field_name, value_ty, fcx.uir().span(view.value)) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if super::errors::is_error_union(sema, field_ty) {
        value_tir = super::errors::coerce_to_error_union(
            sema,
            fcx,
            value_tir,
            field_ty,
            fcx.uir().span(view.value),
        );
    } else if !sema.pool.is_error(value_ty)
        && !sema.pool.is_error(field_ty)
        && !sema.pool.compatible(field_ty, value_ty)
    {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.value),
            DiagCode::TypeMismatch,
            format!(
                "type mismatch: '{}' is '{}', got '{}'",
                sema.pool.str(field_name),
                sema.pool.display(field_ty),
                sema.pool.display(value_ty),
            ),
        ));
    }
    fcx.builder
        .field_assign(target_tir, value_tir, field_ty, span)
}

/// Compound field-path assignment `p.x += v` (M9). Same
/// operator-vs-type rules as bare `CompoundAssign`, with the field
/// type as the LHS.
fn analyze_compound_field_assign(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    let view = fcx.uir().compound_field_assign_view(r);
    let field_name = field_assign_target_name(fcx, view.target);
    let Some((target_tir, field_ty)) = check_field_chain(sema, fcx, scope, view.target, context)
    else {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    };
    let op = view.op;
    let value_tir = analyze_expr_with(
        sema,
        fcx,
        scope,
        view.value,
        NeverMode::Allow,
        context.child(),
    );
    let value_ty = fcx.builder.ty_of(value_tir);

    if field_ty == sema.pool.error_type() {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if check_bindable_value(sema, field_name, value_ty, fcx.uir().span(view.value)) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let is_int = field_ty == sema.pool.int();
    let is_float = field_ty == sema.pool.float();

    if op == CompoundOp::Mod && is_float {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::FloatModulo,
            "operator '%=' is not defined for 'float'".to_string(),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if !is_int && !is_float {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::UnsupportedOperator,
            format!(
                "compound assignment is not defined for '{}'",
                sema.pool.display(field_ty),
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if !sema.pool.is_error(value_ty) && !sema.pool.compatible(field_ty, value_ty) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.value),
            DiagCode::TypeMismatch,
            format!(
                "type mismatch in compound assignment: '{}' is '{}', got '{}'",
                sema.pool.str(field_name),
                sema.pool.display(field_ty),
                sema.pool.display(value_ty),
            ),
        ));
    }

    // Same constant-zero-divisor rule as binary `x / 0`.
    if matches!(op, CompoundOp::Div | CompoundOp::Mod)
        && is_int
        && matches!(const_eval_int(&fcx.uir(), view.value), ConstInt::Value(0))
    {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::DivisionByZero,
            if op == CompoundOp::Div {
                "division by zero".to_string()
            } else {
                "modulo by zero".to_string()
            },
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    fcx.builder
        .compound_field_assign(target_tir, op, field_ty, value_tir, span)
}

/// Check the target of a field-path assignment (M9): walk the
/// `FieldAccess` chain down to its root identifier, require that
/// binding to exist and be mutable, then analyze the whole chain as a
/// normal field access (which re-checks every hop against the struct
/// declarations). Returns the analyzed target and the final field
/// type, or `None` after emitting the root diagnostic.
fn check_field_chain(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    target: InstRef,
    context: SemaExprContext,
) -> Option<(TirRef, TypeId)> {
    if !check_field_assignment_root(sema, fcx, scope, target) {
        return None;
    }
    let target_tir =
        analyze_expr_with(sema, fcx, scope, target, NeverMode::Reject, context.child());
    let field_ty = fcx.builder.ty_of(target_tir);
    Some((target_tir, field_ty))
}

pub(crate) fn check_field_assignment_root(
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
    scope: &Scope,
    target: InstRef,
) -> bool {
    let mut root = target;
    loop {
        match fcx.uir().inst(root).data {
            InstData::FieldAccess { object, .. } => root = object,
            InstData::Var(name) => {
                let root_span = fcx.uir().span(root);
                match scope.lookup_full(name) {
                    Some(binding) if binding.mutable => return true,
                    Some(_) => {
                        sema.sink.emit(Diag::error(
                            root_span,
                            DiagCode::ImmutableAssign,
                            format!(
                                "cannot assign to field of immutable binding '{}'",
                                sema.pool.str(name)
                            ),
                        ));
                        return false;
                    }
                    None => {
                        sema.sink.emit(Diag::error(
                            root_span,
                            DiagCode::UndefinedAssignTarget,
                            format!(
                                "cannot assign to field of undeclared variable '{}'",
                                sema.pool.str(name)
                            ),
                        ));
                        return false;
                    }
                }
            }
            _ => unreachable!("field-assign target chain must be rooted at a Var"),
        }
    }
}

type DestructureField = (u32, Option<StringId>, TypeId);

struct ResolvedDestructureShape {
    fields: Vec<DestructureField>,
    had_error: bool,
}

fn resolve_positional_destructure(
    sema: &mut Sema<'_>,
    value_ty: TypeId,
    span: Span,
    plan: &[(u32, Option<StringId>)],
    shape_fields: &[ryo_core::types::StructField],
    named_struct: bool,
) -> ResolvedDestructureShape {
    let mut fields = Vec::new();
    let mut had_error = false;
    if named_struct {
        // Named structs have no "0"/"1" fields; the by-name
        // spelling is the only shape.
        let names = shape_fields
            .iter()
            .map(|f| sema.pool.str(f.name))
            .collect::<Vec<_>>()
            .join(", ");
        sema.sink.emit(
            Diag::error(
                span,
                DiagCode::DestructurePositionalOnNamed,
                format!(
                    "cannot destructure named struct `{}` positionally — \
                         named structs destructure by field name",
                    sema.pool.display(value_ty),
                ),
            )
            .with_help(format!("write the brace pattern: `{{{names}}} = ...`")),
        );
        had_error = true;
    } else if plan.len() != shape_fields.len() {
        let n = shape_fields.len();
        let m = plan.len();
        // Name the offending side so the user isn't left counting:
        // extra bindings with no field left, or shape fields the
        // pattern leaves unbound.
        let detail = if m > n {
            // Name the bindings with no field left — but never
            // compiler temps: a nested element mints
            // `__ryo_destructure_N`, and leaking one into a
            // user-facing message reads as a compiler bug.
            let extra_named = plan
                .iter()
                .skip(n)
                .filter_map(|(_, b)| *b)
                .filter(|b| !fcx_temp_name(sema, *b))
                .map(|b| format!("'{}'", sema.pool.str(b)))
                .collect::<Vec<_>>();
            if extra_named.is_empty() {
                // Only nested-pattern temps sit past the shape's
                // end — count elements instead of naming internals.
                let k = m - n;
                format!(
                    "{k} extra pattern element{} {} no field to bind",
                    if k == 1 { "" } else { "s" },
                    if k == 1 { "has" } else { "have" },
                )
            } else {
                format!("no field left to bind {}", extra_named.join(", "))
            }
        } else {
            let uncovered = shape_fields
                .iter()
                .skip(m)
                .map(|f| format!("'{}'", sema.pool.str(f.name)))
                .collect::<Vec<_>>()
                .join(", ");
            let (s, is, it) = if n - m == 1 {
                ("", "is", "it")
            } else {
                ("s", "are", "them")
            };
            format!("field{s} {uncovered} {is} not covered — bind {it} or write `_`")
        };
        sema.sink.emit(Diag::error(
            span,
            DiagCode::DestructureArity,
            format!(
                "expected {n} fields, found {m} binding{} — {detail}",
                if m == 1 { "" } else { "s" },
            ),
        ));
        had_error = true;
    } else {
        for (i, (_, bind)) in plan.iter().enumerate() {
            fields.push((i as u32, *bind, shape_fields[i].ty));
        }
    }
    ResolvedDestructureShape { fields, had_error }
}

fn resolve_named_destructure(
    sema: &mut Sema<'_>,
    value_ty: TypeId,
    span: Span,
    plan: &[(u32, Option<StringId>)],
    shape_fields: &[ryo_core::types::StructField],
) -> ResolvedDestructureShape {
    let mut fields = Vec::new();
    let mut had_error = false;
    // Brace pattern. Per-entry resolution:
    // - rename (`{x = quot}` — binding differs from the field
    //   name): field `x` must exist (else DestructureUnknownField)
    //   and binds the rename target (`_` skips the field);
    // - pun (`{q}` — binding equals the field name): field `q`
    //   when the struct has one; otherwise the NEXT UNCOVERED
    //   field in canonical order — the Python-unpack fallback that
    //   makes `{quot, _} = divmod(...)` bind `q` to `quot`;
    // - a field named `_`: the wildcard-rest form — covers every
    //   otherwise-uncovered field as an inline drop.
    let mut covered: std::collections::HashSet<u32> = std::collections::HashSet::new();
    for (selector, bind) in plan {
        let name = StringId::from_raw(*selector);
        let bind = *bind;
        if sema.pool.str(name) == "_" {
            // Explicit bindings after the rest marker hit the
            // covered-field error below.
            for f in shape_fields {
                if covered.insert(f.idx) {
                    fields.push((f.idx, None, f.ty));
                }
            }
            continue;
        }
        let is_pun = bind == Some(name);
        let field = if is_pun {
            match shape_fields.iter().find(|f| f.name == name) {
                Some(f) => Some(f),
                // Unmatched pun: bind the next uncovered field.
                None => shape_fields.iter().find(|f| !covered.contains(&f.idx)),
            }
        } else {
            match shape_fields.iter().find(|f| f.name == name) {
                Some(f) => Some(f),
                None => {
                    sema.sink.emit(Diag::error(
                        span,
                        DiagCode::DestructureUnknownField,
                        format!(
                            "struct `{}` has no field `{}`",
                            sema.pool.display(value_ty),
                            sema.pool.str(name),
                        ),
                    ));
                    had_error = true;
                    continue;
                }
            }
        };
        let Some(field) = field else {
            // More bindings than fields — the positional reading
            // of the arity rule. Name the binding that ran out of
            // fields (renames error above; only puns reach here).
            let n = shape_fields.len();
            let offender = bind
                .map(|b| format!("'{}'", sema.pool.str(b)))
                .unwrap_or_else(|| "`_`".to_string());
            sema.sink.emit(Diag::error(
                span,
                DiagCode::DestructureArity,
                format!("expected {n} fields — no field left to bind {offender}"),
            ));
            had_error = true;
            continue;
        };
        if !covered.insert(field.idx) {
            sema.sink.emit(Diag::error(
                span,
                DiagCode::DuplicateStructField,
                format!(
                    "field '{}' is specified more than once",
                    sema.pool.str(field.name),
                ),
            ));
            had_error = true;
            continue;
        }
        // A rename whose target is `_` skips the field without
        // binding it.
        let bind = bind.filter(|b| sema.pool.str(*b) != "_");
        fields.push((field.idx, bind, field.ty));
    }
    // Full coverage: every field is bound, wildcarded, or rest-
    // covered above — anything still uncovered is an error. Skipped
    // when an entry already errored: the coverage set of a broken
    // pattern is derived noise on top of the real diagnostic.
    let missing: Vec<StringId> = shape_fields
        .iter()
        .filter(|f| !covered.contains(&f.idx))
        .map(|f| f.name)
        .collect();
    if !missing.is_empty() && !had_error {
        let names = missing
            .iter()
            .map(|n| format!("`{}`", sema.pool.str(*n)))
            .collect::<Vec<_>>()
            .join(", ");
        let (noun, pronoun) = if missing.len() == 1 {
            ("field", "it")
        } else {
            ("fields", "them")
        };
        sema.sink.emit(Diag::error(
            span,
            DiagCode::DestructureUnknownField,
            format!(
                "destructuring `{}` does not cover {noun} {names} — \
                     bind {pronoun} or write `_`",
                sema.pool.display(value_ty),
            ),
        ));
        had_error = true;
    }
    ResolvedDestructureShape { fields, had_error }
}

/// Destructuring assignment `pattern = value` (M10): `(a, b) = e`,
/// `{q, r} = e`. Sema resolves the rhs type (anonymous or named
/// struct), validates the pattern against the struct shape — full
/// coverage (bind or `_` every field), no unknown or duplicate
/// fields, no binding collisions — inserts the fresh bindings, and
/// emits one `TirTag::Destructure` whose plan carries canonical field
/// indices and resolved field types. One `FieldAccess` owner token is
/// emitted immediately before it per bound field (the arena-adjacent
/// convention documented on `TirBuilder::destructure`); the ownership
/// pass adopts those as the moved-out fields' fresh owners.
///
/// On any validation error the statement recovers with a `Destructure`
/// whose rhs is `Unreachable`: retained bindings get analysis places,
/// while the error placeholder still prevents the recovery from reaching
/// codegen. Missing bindings insert with the error type so later uses
/// don't cascade.
fn analyze_destructure(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    r: InstRef,
    span: Span,
    context: SemaExprContext,
) -> TirRef {
    let view = fcx.uir().destructure_view(r);
    let value_tir = analyze_expr_with(
        sema,
        fcx,
        scope,
        view.value,
        NeverMode::Allow,
        context.child(),
    );
    let value_ty = fcx.builder.ty_of(value_tir);
    let recovery_start = ryo_core::tir::BindingId::from_index(fcx.binding_table().len());
    if sema.pool.is_error(value_ty) {
        return fail_destructure_registered(
            sema,
            fcx,
            scope,
            &view.plan,
            value_tir,
            recovery_start,
            span,
        );
    }
    // Name the void/never diagnostic after the first USER binding —
    // leading with a compiler temp would leak `__ryo_destructure_N`
    // into a user-facing message.
    let first_bind = view
        .plan
        .iter()
        .find_map(|(_, bind)| bind.filter(|b| !fcx_temp_name(sema, *b)))
        .unwrap_or_else(|| sema.pool.intern_str("_"));
    if check_bindable_value(sema, first_bind, value_ty, fcx.uir().span(view.value)) {
        return fail_destructure_registered(
            sema,
            fcx,
            scope,
            &view.plan,
            value_tir,
            recovery_start,
            span,
        );
    }
    let kind = sema.pool.kind(value_ty);
    if !matches!(
        kind,
        ryo_core::types::TypeKind::Struct | ryo_core::types::TypeKind::AnonStruct
    ) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.value),
            DiagCode::NotAStruct,
            format!(
                "cannot destructure `{}` — destructuring works on structs and tuples",
                sema.pool.display(value_ty),
            ),
        ));
        return fail_destructure_registered(
            sema,
            fcx,
            scope,
            &view.plan,
            value_tir,
            recovery_start,
            span,
        );
    }
    if matches!(kind, ryo_core::types::TypeKind::Struct) && !sema.pool.is_defined_struct(value_ty) {
        // Declared but never defined (cycle / unknown field type) —
        // nominal resolution already diagnosed it. Recover without touching
        // `struct_view`, which panics on undefined structs. (Anon
        // structs are interned whole; they are always defined.)
        return fail_destructure_registered(
            sema,
            fcx,
            scope,
            &view.plan,
            value_tir,
            recovery_start,
            span,
        );
    }
    let shape = sema.pool.struct_view(value_ty);
    let resolved = if view.by_position {
        resolve_positional_destructure(
            sema,
            value_ty,
            span,
            &view.plan,
            &shape.fields,
            matches!(kind, ryo_core::types::TypeKind::Struct),
        )
    } else {
        resolve_named_destructure(sema, value_ty, span, &view.plan, &shape.fields)
    };
    let fields = resolved.fields;
    let mut had_error = resolved.had_error;

    // Temps live in the side table; user bindings insert into the scope.
    let mut owners = Vec::new();
    let mut plan = Vec::with_capacity(fields.len());
    for (field_index, bind, ty) in fields {
        let Some(name) = bind else {
            plan.push((field_index, None, ty));
            continue;
        };
        let is_temp = fcx_temp_name(sema, name);
        let id = if !is_temp && scope.contains_in_current(name) {
            sema.sink.emit(
                Diag::error(
                    span,
                    DiagCode::DuplicateDeclaration,
                    format!(
                        "'{}' is already declared in this scope",
                        sema.pool.str(name),
                    ),
                )
                .with_help(format!(
                    "destructuring declares fresh bindings; to update the \
                     existing variable, assign individually instead: \
                     `{} = <value>`",
                    sema.pool.str(name),
                )),
            );
            had_error = true;
            plan.push((field_index, None, ty));
            scope.insert_binding(fcx, name, sema.pool.error_type(), false, false, span);
            continue;
        } else if !is_temp
            && check_reserved_name(
                sema,
                name,
                span,
                "is a reserved builtin and cannot be redefined",
            )
        {
            had_error = true;
            plan.push((field_index, None, ty));
            scope.insert_binding(fcx, name, sema.pool.error_type(), false, false, span);
            continue;
        } else if is_temp {
            fcx.insert_temp(name, ty, scope.id, span)
        } else if sema.pool.is_copy(ty) {
            scope.insert_dead_store_binding(fcx, name, ty, false, false, span)
        } else {
            scope.insert_binding(fcx, name, ty, false, false, span)
        };
        plan.push((field_index, Some(id), ty));
        owners.push((ty, field_index));
    }

    if had_error {
        return fail_destructure_registered(
            sema,
            fcx,
            scope,
            &view.plan,
            value_tir,
            recovery_start,
            span,
        );
    }

    for &(ty, field_index) in &owners {
        fcx.builder.field_access(value_tir, field_index, ty, span);
    }
    fcx.builder.destructure(value_tir, &plan, span)
}

/// Register destructuring names after failed validation and declare recovery
/// places for newly minted IDs over an `Unreachable` rhs. Existing IDs keep
/// their original places. Recovery fields use sequential numeric indices,
/// never raw named selectors; an empty plan remains a plain `Unreachable`.
fn fail_destructure_registered(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &mut Scope,
    plan: &[(u32, Option<StringId>)],
    value_tir: TirRef,
    recovery_start: ryo_core::tir::BindingId,
    span: Span,
) -> TirRef {
    let error_ty = sema.pool.error_type();
    let mut recovery_plan = Vec::new();
    for (_, bind) in plan {
        let Some(name) = bind else { continue };
        if sema.pool.str(*name) == "_" {
            continue;
        }
        let (id, ty) = if fcx_temp_name(sema, *name) {
            if !fcx.destructure_temps.contains_key(name) {
                fcx.insert_temp(*name, error_ty, scope.id, span);
            }
            let binding = fcx.destructure_temps[name];
            (binding.id, binding.ty)
        } else {
            if !scope.contains_in_current(*name) {
                scope.insert_binding(fcx, *name, error_ty, false, false, span);
            }
            let binding = scope
                .bindings
                .get(name)
                .expect("registered destructure binding");
            (binding.id, binding.ty)
        };
        if id.index() < recovery_start.index()
            || recovery_plan.iter().any(|(_, bound, _)| *bound == Some(id))
        {
            continue;
        }
        let field_index = recovery_plan.len() as u32;
        recovery_plan.push((field_index, Some(id), ty));
    }
    let value_ty = fcx.builder.ty_of(value_tir);
    if recovery_plan.is_empty() {
        return fcx.builder.unreachable(value_ty, span);
    }
    let recovery_value = fcx.builder.unreachable(error_ty, span);
    for &(field_index, _, ty) in &recovery_plan {
        fcx.builder
            .field_access(recovery_value, field_index, ty, span);
    }
    fcx.builder
        .destructure(recovery_value, &recovery_plan, span)
}

/// True for the compiler-temp names astgen mints for nested
/// destructuring patterns (`__ryo_destructure_N`) — those bind in
/// sema's side table, never the user scope.
fn fcx_temp_name(sema: &Sema<'_>, name: StringId) -> bool {
    sema.pool.str(name).starts_with("__ryo_destructure_")
}

/// Variant of [`analyze_block`] that accepts a closure to seed the
/// child scope before analyzing body statements. Used by for-range
/// to inject the loop variable into scope.
fn analyze_block_seeded_iter(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    stmts: impl ExactSizeIterator<Item = InstRef>,
    context: SemaExprContext,
    seed: impl FnOnce(&mut FuncCtx, &mut Scope),
) -> Vec<TirRef> {
    analyze_block_seeded_iter_with_id(sema, fcx, scope, stmts, context, None, seed)
}

fn analyze_block_seeded_iter_with_id(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    stmts: impl ExactSizeIterator<Item = InstRef>,
    context: SemaExprContext,
    structural_id: Option<ryo_core::tir::ScopeId>,
    seed: impl FnOnce(&mut FuncCtx, &mut Scope),
) -> Vec<TirRef> {
    let mut child_scope = Scope {
        id: structural_id.unwrap_or_else(|| fcx.next_scope()),
        parent: Some(scope.into()),
        bindings: HashMap::new(),
    };
    seed(fcx, &mut child_scope);
    let mut tirs = Vec::with_capacity(stmts.len());
    for stmt_ref in stmts {
        tirs.push(analyze_stmt_with_context(
            sema,
            fcx,
            &mut child_scope,
            stmt_ref,
            context,
        ));
    }
    child_scope.drain_dead_stores(sema);
    tirs
}

pub(crate) fn check_condition_bool(
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
    cond_tir: TirRef,
    cond_uir: InstRef,
) {
    // conditions must be bool (spec §3, Control Flow)
    let cond_ty = fcx.builder.ty_of(cond_tir);
    if super::errors::is_error_union(sema, cond_ty) {
        sema.sink.emit(super::errors::direct_use_diag(
            sema,
            fcx.uir().span(cond_uir),
            DiagCode::ConditionNotBool,
            cond_ty,
            "test",
        ));
    } else if !sema.pool.is_error(cond_ty) && cond_ty != sema.pool.bool_() {
        sema.sink.emit(Diag::error(
            fcx.uir().span(cond_uir),
            DiagCode::ConditionNotBool,
            format!(
                "condition must be 'bool', got '{}'",
                sema.pool.display(cond_ty),
            ),
        ));
    }
}

pub(crate) fn resolve_var_decl_type(
    view: &VarDeclView,
    annotated: Option<TypeId>,
    inferred: TypeId,
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
) -> TypeId {
    match annotated {
        Some(annotated) if super::errors::is_error_union(sema, annotated) => annotated,
        Some(annotated) if !sema.pool.compatible(annotated, inferred) => {
            // Anchor the squiggle on the offending value (the
            // initializer) rather than on the whole `[mut] name [:
            // type] = expr` decl span — the type came from the
            // annotation but the *mismatch* is the initializer's
            // fault.
            sema.sink.emit(with_struct_shape_notes(
                Diag::error(
                    fcx.uir().span(view.initializer),
                    DiagCode::TypeMismatch,
                    format!(
                        "type mismatch: '{}' annotated '{}', initializer is '{}'",
                        sema.pool.str(view.name),
                        sema.pool.display(annotated),
                        sema.pool.display(inferred),
                    ),
                ),
                sema.pool,
                annotated,
                inferred,
            ));
            annotated
        }
        Some(annotated) => annotated,
        None => inferred,
    }
}

/// Reject a valueless (`void` or `never`) right-hand side in a
/// binding position: a `void` call produced no value; a `never`
/// expression (e.g. `panic`) diverges before producing one — neither
/// can be bound or assigned. Emits the diagnostic and returns true so
/// the caller can recover; false when `ty` is bindable.
pub(crate) fn check_bindable_value(
    sema: &mut Sema<'_>,
    name: StringId,
    ty: TypeId,
    span: Span,
) -> bool {
    let kind = if ty == sema.pool.void() {
        "void"
    } else if sema.pool.is_never(ty) {
        "never"
    } else {
        return false;
    };
    sema.sink.emit(Diag::error(
        span,
        DiagCode::VoidValueInExpression,
        format!(
            "cannot bind '{}' to a '{}' value: the right-hand side has no value",
            sema.pool.str(name),
            kind,
        ),
    ));
    true
}
