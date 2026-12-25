//! Builtin-call emission and validation — split from `mod.rs`.

use super::{FuncCtx, Scope, Sema, borrow_target_reason};
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::tir::{ParamMode, TirData, TirRef, TirTag};
use ryo_core::types::{StringId, TypeId, TypeKind, ViewKind};
use ryo_core::uir::{CallView, ExtraList, InstData, InstRef, InstTag, Span};

pub(crate) fn utf8_error_union(sema: &mut Sema<'_>) -> Option<TypeId> {
    let error = super::resolution::utf8_error(sema);
    if sema.pool.is_error(error) {
        return None;
    }
    Some(sema.pool.error_union(error, sema.pool.str_()))
}

/// Front-end validation for builtin calls.
pub(crate) fn emit_builtin_call(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
    builtin: &'static crate::builtins::BuiltinFunction,
) -> TirRef {
    let ids = sema.names;
    // Builtins never take ownership of their arguments — every arg
    // is borrowed regardless of declared type.
    let modes = vec![ParamMode::Borrow; arg_tirs.len()];
    // Builtins bypass `check_call`, so check explicit `&` arguments
    // before dispatching to their validation group.
    check_builtin_borrow_modes(sema, fcx, view.name, &view.args);
    if view.name == ids.process_exit
        || view.name == ids.process_argc
        || view.name == ids.process_argv
        || view.name == ids.process_env
        || view.name == ids.io_read_line
    {
        return emit_process_builtin(sema, fcx, view, arg_tirs, span, builtin, modes);
    }
    if view.name == ids.int_to_str || view.name == ids.float_to_str || view.name == ids.bool_to_str
    {
        return emit_conversion_builtin(sema, fcx, view, arg_tirs, span, builtin, modes);
    }
    if view.name == ids.str_push || view.name == ids.bytes_push {
        return emit_push_builtin(sema, fcx, scope, view, arg_tirs, span, builtin);
    }
    match view.name {
        // M9.2: `io_eprint` is the exact twin of `print` — same
        // accepted types, same routing, stderr instead of stdout.
        // TODO(M24): interim call form — replaced by `io.eprint`.
        n if n == ids.print || n == ids.io_eprint => {
            emit_print_like(sema, fcx, view, arg_tirs, &modes, span, builtin)
        }
        n if n == ids.panic => emit_panic(sema, fcx, view, span),
        n if n == ids.assert => emit_assert(sema, fcx, view, arg_tirs, span),
        _ => {
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
    }
}

fn emit_process_builtin(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
    builtin: &'static crate::builtins::BuiltinFunction,
    modes: Vec<ParamMode>,
) -> TirRef {
    let ids = sema.names;
    match view.name {
        n if n == ids.process_exit => {
            if view.args.len() != 1 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "process_exit() takes exactly 1 argument, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
            if sema.pool.is_error(arg_ty) {
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            if !matches!(sema.pool.kind(arg_ty), TypeKind::Int) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(view.args.at(0)),
                    DiagCode::TypeMismatch,
                    format!(
                        "process_exit() argument must be int, got {}",
                        sema.pool.display(arg_ty)
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        n if n == ids.process_argc => {
            if !view.args.is_empty() {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "process_argc() takes exactly 0 arguments, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        // TODO(M28): interim call form — replaced by `process.args`.
        n if n == ids.process_argv => {
            if view.args.len() != 1 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "process_argv() takes exactly 1 argument, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
            if sema.pool.is_error(arg_ty) {
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            if !matches!(sema.pool.kind(arg_ty), TypeKind::Int) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(view.args.at(0)),
                    DiagCode::TypeMismatch,
                    format!(
                        "process_argv() argument must be int, got {}",
                        sema.pool.display(arg_ty)
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        // TODO(M16): interim call form — replaced by `process.env`.
        n if n == ids.process_env => {
            if view.args.len() != 1 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "process_env() takes exactly 1 argument, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
            if sema.pool.is_error(arg_ty) {
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            // `str`/`strview` — the same acceptance as the other string
            // consumers: codegen's `eval_str_or_view_parts` reads the
            // viewed bytes of either.
            if !matches!(
                sema.pool.kind(arg_ty),
                TypeKind::Str | TypeKind::View(ViewKind::Str)
            ) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(view.args.at(0)),
                    DiagCode::TypeMismatch,
                    format!(
                        "process_env() argument must be str, got {}",
                        sema.pool.display(arg_ty)
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        // TODO(M16): interim call form — replaced by
        // `io.read_line() -> IoError!?str`. `io_read_line()` takes no
        // arguments; the runtime maps EOF to the empty string (the
        // M16 `IoError!?str` shape will distinguish EOF from real errors).
        n if n == ids.io_read_line => {
            if !view.args.is_empty() {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "io_read_line() takes exactly 0 arguments, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        _ => unreachable!("builtin routed to the wrong validation group"),
    }
}

fn emit_conversion_builtin(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
    builtin: &'static crate::builtins::BuiltinFunction,
    modes: Vec<ParamMode>,
) -> TirRef {
    let ids = sema.names;
    match view.name {
        n if n == ids.int_to_str => {
            if view.args.len() != 1 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "int_to_str() takes exactly 1 argument, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
            if sema.pool.is_error(arg_ty) {
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            if !matches!(sema.pool.kind(arg_ty), TypeKind::Int) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(view.args.at(0)),
                    DiagCode::TypeMismatch,
                    format!(
                        "int_to_str() argument must be int, got {}",
                        sema.pool.display(arg_ty)
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        n if n == ids.float_to_str => {
            if view.args.len() != 1 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "float_to_str() takes exactly 1 argument, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
            if sema.pool.is_error(arg_ty) {
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            if !matches!(sema.pool.kind(arg_ty), TypeKind::Float) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(view.args.at(0)),
                    DiagCode::TypeMismatch,
                    format!(
                        "float_to_str() argument must be float, got {}",
                        sema.pool.display(arg_ty)
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        n if n == ids.bool_to_str => {
            if view.args.len() != 1 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "bool_to_str() takes exactly 1 argument, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
            if sema.pool.is_error(arg_ty) {
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            if !matches!(sema.pool.kind(arg_ty), TypeKind::Bool) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(view.args.at(0)),
                    DiagCode::TypeMismatch,
                    format!(
                        "bool_to_str() argument must be bool, got {}",
                        sema.pool.display(arg_ty)
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        _ => unreachable!("builtin routed to the wrong validation group"),
    }
}

fn emit_push_builtin(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    scope: &Scope,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
    builtin: &'static crate::builtins::BuiltinFunction,
) -> TirRef {
    let ids = sema.names;
    match view.name {
        n if n == ids.str_push => {
            // str_push(s: inout str, suffix: strview) -> void. Builtins
            // bypass `check_call`, so the `&`/`inout` agreement +
            // mutable-lvalue checks are replayed here against arg 0.
            // M8.4: the suffix is a view — an owned `str` passes as
            // today (codegen reads its ptr+len), a slice passes
            // directly. No `ToView` wrap here: builtins bypass
            // check_call's §3.4 conversion, and wrapping an owned
            // `str` would leave an inst codegen can't lower yet
            // (Task 7) in previously-valid programs.
            if view.args.len() != 2 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "str_push() takes exactly 2 arguments, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let a0 = view.args.at(0);
            let t0 = fcx.builder.ty_of(arg_tirs[0]);
            let t1 = fcx.builder.ty_of(arg_tirs[1]);
            if !matches!(sema.pool.kind(t0), TypeKind::Str)
                || !matches!(sema.pool.kind(t1), TypeKind::Str | TypeKind::View(_))
            {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(a0),
                    DiagCode::TypeMismatch,
                    "str_push(s: inout str, suffix: strview): first argument must be str, suffix must be str or strview".to_string(),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            // arg 0 must be `&<mut str>`: a Borrow whose target is an
            // assignable lvalue (Task 6's helper).
            let inner = match fcx.uir().inst(a0).data {
                InstData::Borrow(i) => i,
                _ => {
                    sema.sink.emit(Diag::error(
                        fcx.uir().span(a0),
                        DiagCode::BorrowMismatch,
                        "str_push's first argument is `inout str` and requires `&`".to_string(),
                    ));
                    return fcx.builder.unreachable(sema.pool.error_type(), span);
                }
            };
            if let Some(reason) = borrow_target_reason(sema, fcx, scope, inner) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(a0),
                    DiagCode::BorrowMismatch,
                    format!("cannot borrow this expression as mutable: {}", reason),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            // W0003 case A: the suffix parameter is `strview` —
            // materializing a slice to feed it is a redundant copy.
            warn_redundant_materialize_builtin_arg(
                sema,
                fcx,
                view.args.at(1),
                arg_tirs[1],
                "str_push",
            );
            let modes = vec![ParamMode::Inout, ParamMode::Borrow];
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        n if n == ids.bytes_push => {
            // bytes_push(b: inout bytes, x: int) -> void (M8.4.2
            // stopgap: the byte is an `int` range-checked 0-255 at
            // runtime; becomes `u8` at M20). Mirrors the str_push
            // arm's inout/lvalue machinery; appends a SINGLE byte.
            if view.args.len() != 2 {
                sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ArityMismatch,
                    format!(
                        "bytes_push() takes exactly 2 arguments, got {}",
                        view.args.len()
                    ),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let a0 = view.args.at(0);
            let t0 = fcx.builder.ty_of(arg_tirs[0]);
            let t1 = fcx.builder.ty_of(arg_tirs[1]);
            if !matches!(sema.pool.kind(t0), TypeKind::Bytes)
                || !matches!(sema.pool.kind(t1), TypeKind::Int)
            {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(a0),
                    DiagCode::TypeMismatch,
                    "bytes_push(b: inout bytes, x: int): first argument must be bytes, second must be int".to_string(),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            // arg 0 must be `&<mut bytes>`: a Borrow whose target is an
            // assignable lvalue.
            let inner = match fcx.uir().inst(a0).data {
                InstData::Borrow(i) => i,
                _ => {
                    sema.sink.emit(Diag::error(
                        fcx.uir().span(a0),
                        DiagCode::BorrowMismatch,
                        "bytes_push's first argument is `inout bytes` and requires `&`".to_string(),
                    ));
                    return fcx.builder.unreachable(sema.pool.error_type(), span);
                }
            };
            if let Some(reason) = borrow_target_reason(sema, fcx, scope, inner) {
                sema.sink.emit(Diag::error(
                    fcx.uir().span(a0),
                    DiagCode::BorrowMismatch,
                    format!("cannot borrow this expression as mutable: {}", reason),
                ));
                return fcx.builder.unreachable(sema.pool.error_type(), span);
            }
            let modes = vec![ParamMode::Inout, ParamMode::Borrow];
            let ret_ty = builtin.return_type(sema.pool);
            fcx.builder
                .builtin_call(view.name, arg_tirs, &modes, ret_ty, span)
        }
        _ => unreachable!("builtin routed to the wrong validation group"),
    }
}

fn check_builtin_borrow_modes(
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
    name: StringId,
    args: &ExtraList<'_, InstRef>,
) {
    let push_modes = name == sema.names.str_push || name == sema.names.bytes_push;
    for (idx, arg_uir) in args.iter().enumerate() {
        let arg_is_borrow = matches!(fcx.uir().inst(arg_uir).tag, InstTag::Borrow);
        let param_is_inout = push_modes && idx == 0;
        if arg_is_borrow && !param_is_inout {
            sema.sink.emit(
                Diag::error(
                    fcx.uir().span(arg_uir),
                    DiagCode::BorrowMismatch,
                    format!(
                        "argument {} is passed by `&` but parameter is not `inout`",
                        idx + 1
                    ),
                )
                .with_help("remove the `&`, or declare the parameter `inout`"),
            );
        }
    }
}

/// W0003 case A (M8.4.1.2, generalized M8.4.2): is this UIR argument
/// syntactically a `str(view)` / `bytes(bview)` materialize call?
/// Returns the type name when so. Mirrors the intercept condition in
/// `check_call` — a call-form type name with no user declaration
/// carrying it (a user-defined `fn str`/`fn bytes` shadows the
/// intercept, so its calls never warn).
pub(crate) fn materialize_name(
    sema: &Sema<'_>,
    fcx: &FuncCtx,
    arg_uir: InstRef,
) -> Option<&'static str> {
    let name = match fcx.uir().inst(arg_uir).tag {
        InstTag::Call => fcx.uir().call_view(arg_uir).name,
        InstTag::ErrorConstruct => {
            super::expr::candidates::unqualified_call_candidate_name(sema, &fcx.uir(), arg_uir)?
        }
        _ => return None,
    };
    let owner_name = if name == sema.names.str_ {
        "str"
    } else if name == sema.names.bytes {
        "bytes"
    } else {
        return None;
    };
    if sema.name_to_decl.contains_key(&name) {
        return None;
    }
    Some(owner_name)
}

/// W0003 case A for view-accepting builtins (M8.4.1.2, generalized
/// M8.4.2): `print` and the push suffixes take view arguments directly,
/// so a `str(view)` / `bytes(bview)` materialize call in that position
/// is a redundant allocation.
pub(crate) fn warn_redundant_materialize_builtin_arg(
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
    arg_uir: InstRef,
    arg_tir: TirRef,
    builtin: &str,
) {
    let Some(owner_name) = materialize_name(sema, fcx, arg_uir) else {
        return;
    };
    let (owner_ty, view_name) = match owner_name {
        "str" => (sema.pool.str_(), "strview"),
        _ => (sema.pool.bytes(), "bytesview"),
    };
    if fcx.builder.ty_of(arg_tir) == owner_ty {
        sema.warnings.push(Diag::warning(
            fcx.uir().span(arg_uir),
            DiagCode::RedundantMaterialize,
            format!(
                "redundant `{owner_name}(...)` — `{builtin}` accepts `{view_name}` arguments directly, with no allocation (drop the `{owner_name}(...)` call)"
            ),
        ));
    }
}

/// M8.4.1.2 `str(view)` materialization: validate the single `strview`
/// argument and emit the str-returning call to the synthesized
/// `__ryo_str_from_view` runtime callee (mirrors the `int_to_str` arm of
/// `emit_builtin_call`). The ownership pass seeds the str-returning Call
/// as a fresh owner by construction; codegen lowers it via the same sret
/// stack-slot pattern as `int_to_str`.
pub(crate) fn emit_str_materialize(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
) -> TirRef {
    if view.args.len() != 1 {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            format!("str() takes exactly 1 argument, got {}", view.args.len()),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    // Builtins never take `inout`: `&` is rejected exactly like the
    // table builtins (mirrors `int_to_str(&c)`).
    if matches!(fcx.uir().inst(view.args.at(0)).tag, InstTag::Borrow) {
        sema.sink.emit(
            Diag::error(
                fcx.uir().span(view.args.at(0)),
                DiagCode::BorrowMismatch,
                "argument 1 is passed by `&` but parameter is not `inout`".to_string(),
            )
            .with_help("remove the `&`, or declare the parameter `inout`"),
        );
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
    if sema.pool.is_error(arg_ty) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    // The gate must be `strview` specifically: a `bytesview` argument
    // would lower to a copy WITHOUT UTF-8 validation, breaking "str is
    // valid UTF-8 by construction".
    if !matches!(sema.pool.kind(arg_ty), TypeKind::View(ViewKind::Str)) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.args.at(0)),
            DiagCode::TypeMismatch,
            format!(
                "str() argument must be strview, got {}",
                sema.pool.display(arg_ty)
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    // The synthesized callee name is unshadowable — user code cannot
    // declare `__ryo_`-prefixed identifiers (ReservedIdentifier) — so
    // codegen's name-match on the callee is unambiguous, and a
    // user-defined `fn str` (which wins in `check_call`) still lowers
    // as an ordinary user call.
    let callee = sema.pool.intern_str("__ryo_str_from_view");
    fcx.builder.builtin_call(
        callee,
        arg_tirs,
        &[ParamMode::Borrow],
        sema.pool.str_(),
        span,
    )
}

/// M8.4.2 `bytes(bview)` materialization: validate the single
/// `bytesview` argument and emit the bytes-returning call to the
/// synthesized `__ryo_bytes_from_view` runtime callee (mirrors
/// [`emit_str_materialize`]). The ownership pass seeds the
/// bytes-returning Call as a fresh owner by construction; codegen
/// lowers it via the packed-u128 producer ABI.
pub(crate) fn emit_bytes_materialize(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
) -> TirRef {
    if view.args.len() != 1 {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            format!("bytes() takes exactly 1 argument, got {}", view.args.len()),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    // Builtins never take `inout`: `&` is rejected exactly like the
    // table builtins.
    if matches!(fcx.uir().inst(view.args.at(0)).tag, InstTag::Borrow) {
        sema.sink.emit(
            Diag::error(
                fcx.uir().span(view.args.at(0)),
                DiagCode::BorrowMismatch,
                "argument 1 is passed by `&` but parameter is not `inout`".to_string(),
            )
            .with_help("remove the `&`, or declare the parameter `inout`"),
        );
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
    if sema.pool.is_error(arg_ty) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if !matches!(sema.pool.kind(arg_ty), TypeKind::View(ViewKind::Bytes)) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.args.at(0)),
            DiagCode::TypeMismatch,
            format!(
                "bytes() argument must be bytesview, got {}",
                sema.pool.display(arg_ty)
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    // The synthesized callee name is unshadowable — user code cannot
    // declare `__ryo_`-prefixed identifiers (ReservedIdentifier).
    let callee = sema.pool.intern_str("__ryo_bytes_from_view");
    fcx.builder.builtin_call(
        callee,
        arg_tirs,
        &[ParamMode::Borrow],
        sema.pool.bytes(),
        span,
    )
}

pub(crate) fn emit_panic(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    span: Span,
) -> TirRef {
    if view.args.len() != 1 {
        // panic takes exactly one message argument (spec §7.6)
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            format!("panic() takes exactly 1 argument, got {}", view.args.len()),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    if !matches!(fcx.uir().inst(view.args.at(0)).tag, InstTag::StrLiteral) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.args.at(0)),
            DiagCode::BuiltinArgKind,
            "panic() argument must be a string literal",
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    let user_msg_id = match fcx.uir().inst(view.args.at(0)).data {
        InstData::Str(id) => id,
        _ => unreachable!("StrLiteral tag implies Str data"),
    };
    build_panic_call(sema, fcx, user_msg_id, "panicked", span)
}

pub(crate) fn emit_assert(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
) -> TirRef {
    if view.args.len() != 2 {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            format!(
                "assert() takes exactly 2 arguments (condition, message), got {}",
                view.args.len()
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let cond_ty = fcx.builder.ty_of(arg_tirs[0]);
    if !sema.pool.compatible(cond_ty, sema.pool.bool_()) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.args.at(0)),
            DiagCode::TypeMismatch,
            format!(
                "assert() condition must be 'bool', got '{}'",
                sema.pool.display(cond_ty),
            ),
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    if !matches!(fcx.uir().inst(view.args.at(1)).tag, InstTag::StrLiteral) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.args.at(1)),
            DiagCode::BuiltinArgKind,
            "assert() message must be a string literal",
        ));
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }

    let user_msg_id = match fcx.uir().inst(view.args.at(1)).data {
        InstData::Str(id) => id,
        _ => unreachable!("StrLiteral tag implies Str data"),
    };

    let neg_cond = fcx
        .builder
        .unary(TirTag::BoolNot, sema.pool.bool_(), arg_tirs[0], span);

    let panic_call = build_panic_call(sema, fcx, user_msg_id, "assertion failed", span);
    let panic_stmt = fcx
        .builder
        .unary(TirTag::ExprStmt, sema.pool.void(), panic_call, span);

    fcx.builder
        .if_stmt(neg_cond, &[panic_stmt], &[], None, sema.pool.void(), span)
}

pub(crate) fn build_panic_call(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    user_msg_id: StringId,
    prefix: &str,
    span: Span,
) -> TirRef {
    let user_msg = sema.pool.str(user_msg_id).to_string();
    let (line, col) = byte_offset_to_line_col(sema.source, span.start);
    let func_name = sema.pool.str(fcx.builder.name());
    let formatted = format!(
        "{} at {}:{}:{} in {}(): {}\n",
        prefix,
        sema.file_path.display(),
        line,
        col,
        func_name,
        user_msg
    );
    let msg_len = formatted.len() as i64;
    let formatted_id = sema.pool.intern_str(&formatted);

    let str_ref = fcx.builder.str_const(formatted_id, sema.pool.str_(), span);
    let len_ref = fcx.builder.int_const(msg_len, sema.pool.int(), span);
    let panic_name = sema.pool.intern_str("__ryo_panic");
    fcx.builder.builtin_call(
        panic_name,
        &[str_ref, len_ref],
        &[ParamMode::Borrow, ParamMode::Borrow],
        sema.pool.never(),
        span,
    )
}

pub(crate) fn check_print_args(
    sema: &mut Sema<'_>,
    fcx: &FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    span: Span,
    builtin: &str,
) -> bool {
    if view.args.len() != 1 {
        sema.sink.emit(Diag::error(
            span,
            DiagCode::ArityMismatch,
            format!(
                "{builtin}() takes exactly 1 argument, got {}",
                view.args.len()
            ),
        ));
        return false;
    }
    let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
    if super::errors::is_error_union(sema, arg_ty) {
        sema.sink.emit(super::errors::direct_use_diag(
            sema,
            fcx.uir().span(view.args.at(0)),
            DiagCode::TypeMismatch,
            arg_ty,
            "print",
        ));
        return false;
    }
    if sema.pool.is_error(arg_ty) {
        return false;
    }
    if !matches!(
        sema.pool.kind(arg_ty),
        TypeKind::Str
            | TypeKind::Bytes
            | TypeKind::View(_)
            | TypeKind::Int
            | TypeKind::Float
            | TypeKind::Bool
            | TypeKind::Struct
            | TypeKind::AnonStruct
            | TypeKind::Enum
    ) {
        sema.sink.emit(Diag::error(
            fcx.uir().span(view.args.at(0)),
            DiagCode::TypeMismatch,
            format!(
                "{builtin}() argument must be str, strview, bytes, bytesview, int, float, bool, struct, enum, or tuple, got {}",
                sema.pool.display(arg_ty)
            ),
        ));
        return false;
    }
    true
}

/// Shared body of the `print` / `io_eprint` builtin arms (M9.2 makes
/// `io_eprint` the exact twin of `print`, stderr instead of stdout):
/// full type parity via [`check_print_args`], then the same TIR-level
/// rewrites. M8.4.2: bytes/bytesview renders the escaped repr — rewrite
/// to `<builtin>(__ryo_bytes_repr(arg))` so the repr temp is a normal
/// ownership-tracked str producer (a codegen-synthesized temp would
/// never be freed). M9.1 (+M11 enums): int/float/bool/struct/enum renders
/// the Debug repr — rewrite to `<builtin>(DebugRepr(arg))` for the same
/// reason (DebugRepr borrows its operand; its str result is a normal owned
/// temp).
fn emit_print_like(
    sema: &mut Sema<'_>,
    fcx: &mut FuncCtx,
    view: &CallView<'_>,
    arg_tirs: &[TirRef],
    modes: &[ParamMode],
    span: Span,
    builtin: &'static crate::builtins::BuiltinFunction,
) -> TirRef {
    // The dispatch arm already matched `view.name` to this `builtin`,
    // so `builtin.name` is the callee's `&'static str` — no pool lookup,
    // no per-call `String` allocation (I-147's class).
    let name = builtin.name;
    if !check_print_args(sema, fcx, view, arg_tirs, span, name) {
        return fcx.builder.unreachable(sema.pool.error_type(), span);
    }
    let arg_ty = fcx.builder.ty_of(arg_tirs[0]);
    let owned_args;
    let effective: &[TirRef] = match sema.pool.kind(arg_ty) {
        TypeKind::Bytes | TypeKind::View(ViewKind::Bytes) => {
            let callee = sema.pool.intern_str("__ryo_bytes_repr");
            let repr = fcx.builder.builtin_call(
                callee,
                &[arg_tirs[0]],
                &[ParamMode::Borrow],
                sema.pool.str_(),
                span,
            );
            owned_args = vec![repr];
            &owned_args
        }
        TypeKind::Int
        | TypeKind::Float
        | TypeKind::Bool
        | TypeKind::Struct
        | TypeKind::AnonStruct
        | TypeKind::Enum => {
            let repr = fcx.builder.push_typed(
                TirTag::DebugRepr,
                TirData::UnOp(arg_tirs[0]),
                sema.pool.str_(),
                span,
            );
            owned_args = vec![repr];
            &owned_args
        }
        _ => arg_tirs,
    };
    // W0003 case A: `print`/`io_eprint` take `strview`/`bytesview`
    // directly. Warn on the pre-rewrite argument: for str
    // `effective == arg_tirs` anyway, and for bytes the rewritten repr
    // call is str-typed, which would never match the `bytes` owner
    // type.
    warn_redundant_materialize_builtin_arg(sema, fcx, view.args.at(0), arg_tirs[0], name);
    let ret_ty = builtin.return_type(sema.pool);
    fcx.builder
        .builtin_call(view.name, effective, modes, ret_ty, span)
}

// Column counts unicode codepoints, not bytes — matches editor conventions.
pub(crate) fn byte_offset_to_line_col(source: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut col = 1;
    for (i, ch) in source.char_indices() {
        if i >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}
