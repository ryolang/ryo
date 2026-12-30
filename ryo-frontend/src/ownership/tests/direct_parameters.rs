use super::super::*;
use super::common::*;
use ryo_core::extra::ExtraRange;
use ryo_core::flow::Flow;
use ryo_core::tir::{BindingId, ParamMode, TirBuilder, TirData, TirParam, TirRef, TirTag};
use ryo_core::types::{EnumVariantDef, InternPool, StructFlags, TypeId, VariantKind};

fn transformed(flow: &Flow, pool: &InternPool, target: TirRef, replacement: TirRef) -> Flow {
    flow.transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(pool)
        .expect("direct parameter operand must publish")
}

fn assert_clean(flow: &Flow, pool: &InternPool) {
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(flow, pool, &mut sink);
    let diags = sink.into_diags();
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "direct parameter operand must preserve ownership: {diags:?}"
    );
}

fn unary_str_fixture(
    tag: TirTag,
    result_ty: TypeId,
    function_ty: TypeId,
    mode: ParamMode,
    parameter_backed: bool,
) -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        mode,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], function_ty, Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, false);
    let initial = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, false, str_ty, initial, Span::EMPTY);
    let read = builder.var(
        if parameter_backed {
            BindingId::from_index(0)
        } else {
            local
        },
        str_ty,
        Span::EMPTY,
    );
    let target = builder.push_typed(tag, TirData::UnOp(read), result_ty, Span::EMPTY);
    let replacement =
        builder.push_typed(tag, TirData::UnOp(TirRef::param(0)), result_ty, Span::EMPTY);
    let root = if tag == TirTag::Return {
        target
    } else {
        builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY)
    };
    let tir = builder.finish(&[decl, root]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

fn binary_fixture(tag: TirTag) -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let ty = if tag == TirTag::StrConcat {
        pool.str_()
    } else {
        pool.bytes()
    };
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), ty, false);
    let initial = if tag == TirTag::StrConcat {
        builder.str_const(pool.intern_str("heap payload"), ty, Span::EMPTY)
    } else {
        builder.bytes_const(pool.intern_str("heap payload"), ty, Span::EMPTY)
    };
    let suffix = if tag == TirTag::StrConcat {
        builder.str_const(pool.intern_str(" suffix"), ty, Span::EMPTY)
    } else {
        builder.bytes_const(pool.intern_str(" suffix"), ty, Span::EMPTY)
    };
    let decl = builder.var_decl(local, false, ty, initial, Span::EMPTY);
    let read = builder.var(local, ty, Span::EMPTY);
    let target = builder.binary(tag, ty, read, suffix, Span::EMPTY);
    let replacement = builder.binary(tag, ty, TirRef::param(0), suffix, Span::EMPTY);
    let stmt = builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = builder.finish(&[decl, stmt]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

fn aggregate_fixture(enum_literal: bool) -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let int = pool.int();
    let text_name = pool.intern_str("text");
    let count_name = pool.intern_str("count");
    let ty = if enum_literal {
        let name = pool.intern_str("Pair");
        let ty = pool.declare_enum(ryo_core::declaration::DeclId::synthetic(0), name);
        let variant_name = pool.intern_str("Both");
        pool.define_enum(
            ty,
            name,
            &[EnumVariantDef {
                name: variant_name,
                kind: VariantKind::Tuple,
                fields: vec![(text_name, str_ty), (count_name, int)],
            }],
            StructFlags::default(),
        );
        ty
    } else {
        pool.anon_struct(&[(text_name, str_ty), (count_name, int)])
    };
    let main = pool.intern_str("main");
    let params = vec![
        TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("text"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        ),
        TirParam::new(
            BindingId::from_index(1),
            pool.intern_str("count"),
            int,
            ParamMode::Borrow,
            Span::EMPTY,
        ),
    ];
    let mut builder = TirBuilder::new(main, params, pool.void(), Span::EMPTY);
    let text = test_declare(&mut builder, pool.intern_str("x"), str_ty, false);
    let text_init = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let text_decl = builder.var_decl(text, false, str_ty, text_init, Span::EMPTY);
    let count = test_declare(&mut builder, pool.intern_str("y"), int, false);
    let count_init = builder.int_const(1, int, Span::EMPTY);
    let count_decl = builder.var_decl(count, false, int, count_init, Span::EMPTY);
    let text_read = builder.var(text, str_ty, Span::EMPTY);
    let count_read = builder.var(count, int, Span::EMPTY);
    let target = if enum_literal {
        builder.enum_lit(
            ty,
            0,
            false,
            &[(0, text_read), (1, count_read)],
            Span::EMPTY,
        )
    } else {
        builder.struct_lit(ty, &[(0, text_read), (1, count_read)], Span::EMPTY)
    };
    let replacement = if enum_literal {
        builder.enum_lit(
            ty,
            0,
            false,
            &[(0, TirRef::param(0)), (1, TirRef::param(1))],
            Span::EMPTY,
        )
    } else {
        builder.struct_lit(
            ty,
            &[(0, TirRef::param(0)), (1, TirRef::param(1))],
            Span::EMPTY,
        )
    };
    let stmt = builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = builder.finish(&[text_decl, count_decl, stmt]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

fn debug_repr_fixture() -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let text_name = pool.intern_str("text");
    let pair = pool.anon_struct(&[(text_name, str_ty)]);
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        pair,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), pair, Span::EMPTY);
    let target = builder.push_typed(TirTag::DebugRepr, TirData::UnOp(read), str_ty, Span::EMPTY);
    let replacement = builder.push_typed(
        TirTag::DebugRepr,
        TirData::UnOp(TirRef::param(0)),
        str_ty,
        Span::EMPTY,
    );
    let stmt = builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = builder.finish(&[stmt]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

fn error_message_fixture() -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let error_name = pool.intern_str("E");
    let error = pool.declare_error(ryo_core::declaration::DeclId::synthetic(0), error_name);
    let text_name = pool.intern_str("text");
    pool.define_error(
        error,
        EnumVariantDef {
            name: error_name,
            kind: VariantKind::Tuple,
            fields: vec![(text_name, str_ty)],
        },
    );
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        error,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), error, false);
    let text = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let initial = builder.enum_lit(error, 0, false, &[(0, text)], Span::EMPTY);
    let decl = builder.var_decl(local, false, error, initial, Span::EMPTY);
    let read = builder.var(local, error, Span::EMPTY);
    let target = builder.push_typed(
        TirTag::ErrorMessage,
        TirData::UnOp(read),
        str_ty,
        Span::EMPTY,
    );
    let replacement = builder.push_typed(
        TirTag::ErrorMessage,
        TirData::UnOp(TirRef::param(0)),
        str_ty,
        Span::EMPTY,
    );
    let stmt = builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = builder.finish(&[decl, stmt]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

fn error_union_fixture() -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let error_name = pool.intern_str("E");
    let error = pool.declare_error(ryo_core::declaration::DeclId::synthetic(0), error_name);
    pool.define_error(
        error,
        EnumVariantDef {
            name: error_name,
            kind: VariantKind::Unit,
            fields: vec![],
        },
    );
    let set = pool.error_set(&[error]);
    let union = pool.error_union(set, str_ty);
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, false);
    let initial = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, false, str_ty, initial, Span::EMPTY);
    let read = builder.var(local, str_ty, Span::EMPTY);
    let target = builder.error_union_coerce(read, union, Span::EMPTY);
    let replacement = builder.error_union_coerce(TirRef::param(0), union, Span::EMPTY);
    let stmt = builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = builder.finish(&[decl, stmt]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

fn slice_fixture() -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let int = pool.int();
    let view = pool.str_view();
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let start = builder.int_const(0, int, Span::EMPTY);
    let end = builder.int_const(1, int, Span::EMPTY);
    let target = builder.slice(read, Some(start), Some(end), view, Span::EMPTY);
    let replacement = builder.slice(TirRef::param(0), Some(start), Some(end), view, Span::EMPTY);
    let tir = builder.finish(&[target]);
    let flow = Flow::build(&tir, &pool);
    (transformed(&flow, &pool, target, replacement), pool)
}

#[test]
fn direct_parameter_str_concat_operand() {
    let (flow, pool) = binary_fixture(TirTag::StrConcat);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_bytes_concat_operand() {
    let (flow, pool) = binary_fixture(TirTag::BytesConcat);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_debug_repr_operand() {
    let (flow, pool) = debug_repr_fixture();
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_error_message_operand() {
    let (flow, pool) = error_message_fixture();
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_error_union_coerce_operand() {
    let (flow, pool) = error_union_fixture();
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_struct_lit_payloads() {
    let (flow, pool) = aggregate_fixture(false);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_enum_lit_payloads() {
    let (flow, pool) = aggregate_fixture(true);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_return_is_rejected_by_availability() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], str_ty, Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, false);
    let initial = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, false, str_ty, initial, Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let target = builder.push_typed(TirTag::Return, TirData::UnOp(read), str_ty, Span::EMPTY);
    let replacement = builder.push_typed(
        TirTag::Return,
        TirData::UnOp(TirRef::param(0)),
        str_ty,
        Span::EMPTY,
    );
    let tir = builder.finish(&[decl, target]);
    let flow = Flow::build(&tir, &pool);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(&pool)
        .expect_err("direct Return operands are excluded by availability");
    assert_eq!(error, "Flow terminator value does not match its Return");
}

#[test]
fn direct_parameter_to_view_operand() {
    let pool = InternPool::new();
    let view = pool.str_view();
    let void = pool.void();
    let (flow, pool) = unary_str_fixture(TirTag::ToView, view, void, ParamMode::Borrow, true);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_slice_operand() {
    let (flow, pool) = slice_fixture();
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_field_access_reports_root_name() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let text_name = pool.intern_str("text");
    let pair = pool.anon_struct(&[(text_name, str_ty)]);
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        pair,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), pair, Span::EMPTY);
    let target = builder.field_access(read, 0, str_ty, Span::EMPTY);
    let replacement = builder.field_access(TirRef::param(0), 0, str_ty, Span::EMPTY);
    let dest = test_declare(&mut builder, pool.intern_str("y"), str_ty, false);
    let dest_decl = builder.var_decl(dest, false, str_ty, target, Span::EMPTY);
    let tir = builder.finish(&[dest_decl]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, target, replacement);
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    let diags = sink.into_diags();
    let errors: Vec<_> = diags
        .iter()
        .filter(|diag| diag.code == DiagCode::MoveOutOfField)
        .collect();
    assert_eq!(
        errors.len(),
        1,
        "expected the field-move diagnostic: {diags:?}"
    );
    assert!(errors[0].message.contains("cannot move field `text`"));
    assert!(errors[0].message.contains("f(p.text)"));
}

#[test]
fn direct_parameter_view_binding_uses_non_local_storage() {
    let mut pool = InternPool::new();
    let view = pool.str_view();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        view,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), view, false);
    let read = builder.var(BindingId::from_index(0), view, Span::EMPTY);
    let decl = builder.var_decl(local, false, view, read, Span::EMPTY);
    let replacement = builder.var_decl(local, false, view, TirRef::param(0), Span::EMPTY);
    let tir = builder.finish(&[decl]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, decl, replacement);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sidecar
            .drops
            .iter()
            .all(|drop| drop.target != ValueId::param(0)),
        "caller-owned view storage must not be released: {:?}",
        sidecar.drops
    );
}

#[test]
fn direct_parameter_materialize_view_does_not_warn() {
    let mut pool = InternPool::new();
    let view = pool.str_view();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        view,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), view, Span::EMPTY);
    let callee = pool.intern_str("__ryo_str_from_view");
    let call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &[read],
        &[ParamMode::Borrow],
        str_ty,
        Span::EMPTY,
    );
    let replacement = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &[TirRef::param(0)],
        &[ParamMode::Borrow],
        str_ty,
        Span::EMPTY,
    );
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, false);
    let decl = builder.var_decl(local, false, str_ty, call, Span::EMPTY);
    let tir = builder.finish(&[decl]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, call, replacement);
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    let diags = sink.into_diags();
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "direct view materialization must remain valid: {diags:?}"
    );
    assert!(
        !diags
            .iter()
            .any(|diag| diag.code == DiagCode::RedundantMaterialize),
        "a caller-owned view must not trigger a redundant-copy warning: {diags:?}"
    );
}

#[test]
fn direct_parameter_compound_assign_operand() {
    let mut pool = InternPool::new();
    let int = pool.int();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), int, true);
    let initial = builder.int_const(1, int, Span::EMPTY);
    let decl = builder.var_decl(local, true, int, initial, Span::EMPTY);
    let read = builder.var(local, int, Span::EMPTY);
    let target = builder.compound_assign(
        local,
        ryo_core::ast::CompoundOp::Add,
        int,
        read,
        Span::EMPTY,
    );
    let replacement = builder.compound_assign(
        local,
        ryo_core::ast::CompoundOp::Add,
        int,
        TirRef::param(0),
        Span::EMPTY,
    );
    let tir = builder.finish(&[decl, target]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, target, replacement);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_destructure_operand() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let int = pool.int();
    let text_name = pool.intern_str("text");
    let count_name = pool.intern_str("count");
    let pair = pool.anon_struct(&[(text_name, str_ty), (count_name, int)]);
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        pair,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), pair, false);
    let text = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let count = builder.int_const(1, int, Span::EMPTY);
    let initial = builder.struct_lit(pair, &[(0, text), (1, count)], Span::EMPTY);
    let decl = builder.var_decl(local, false, pair, initial, Span::EMPTY);
    let text_binding = test_declare(&mut builder, text_name, str_ty, false);
    let count_binding = test_declare(&mut builder, count_name, int, false);
    let read = builder.var(BindingId::from_index(0), pair, Span::EMPTY);
    let text_token = builder.field_access(read, 0, str_ty, Span::EMPTY);
    let count_token = builder.field_access(read, 1, int, Span::EMPTY);
    let target = builder.destructure(
        read,
        &[
            (0, Some(text_binding), str_ty),
            (1, Some(count_binding), int),
        ],
        Span::EMPTY,
    );
    let replacement_text = builder.field_access(TirRef::param(0), 0, str_ty, Span::EMPTY);
    let replacement_count = builder.field_access(TirRef::param(0), 1, int, Span::EMPTY);
    let mut tir = builder.finish(&[decl, target]);
    let range = ExtraRange {
        offset: tir.extra.len() as u32,
        len: 8,
    };
    tir.extra.extend_from_slice(&[
        TirRef::param(0).raw(),
        2,
        0,
        text_binding.raw() + 1,
        str_ty.raw(),
        1,
        count_binding.raw() + 1,
        int.raw(),
    ]);
    let flow = Flow::build(&tir, &pool);
    let flow = flow
        .transform()
        .replace_value(
            ValueId::from_tir(text_token),
            flow.values().inst(ValueId::from_tir(replacement_text)).data,
        )
        .replace_value(
            ValueId::from_tir(count_token),
            flow.values()
                .inst(ValueId::from_tir(replacement_count))
                .data,
        )
        .replace_value(
            ValueId::from_tir(target),
            TirData::Extra(range).map_refs(ValueId::from_tir),
        )
        .finish(&pool)
        .expect("direct destructure operand must publish");
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_match_arm_result_is_rejected() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let condition = builder.bool_const(true, pool.bool_(), Span::EMPTY);
    let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
    let second = builder.str_const(pool.intern_str("second"), str_ty, Span::EMPTY);
    let target = builder.match_expr(
        condition,
        str_ty,
        &[
            ryo_core::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(first),
            },
            ryo_core::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(second),
            },
        ],
        Span::EMPTY,
    );
    let replacement = builder.match_expr(
        condition,
        str_ty,
        &[
            ryo_core::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(TirRef::param(0)),
            },
            ryo_core::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(second),
            },
        ],
        Span::EMPTY,
    );
    let stmt = builder.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = builder.finish(&[stmt]);
    let flow = Flow::build(&tir, &pool);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(&pool)
        .expect_err("direct Match arm results are excluded by checked publication");
    assert_eq!(error, "malformed Match arm");
}

#[test]
fn direct_parameter_loop_assignment_operand() {
    let mut pool = InternPool::new();
    let int = pool.int();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), int, true);
    let initial = builder.int_const(1, int, Span::EMPTY);
    let decl = builder.var_decl(local, true, int, initial, Span::EMPTY);
    let condition = builder.bool_const(true, pool.bool_(), Span::EMPTY);
    let read = builder.var(local, int, Span::EMPTY);
    let target = builder.assign(local, int, read, Span::EMPTY);
    let replacement = builder.assign(local, int, TirRef::param(0), Span::EMPTY);
    let break_inst = builder.break_stmt(pool.void(), Span::EMPTY);
    let loop_inst = builder.while_loop(condition, &[target, break_inst], pool.void(), Span::EMPTY);
    let tir = builder.finish(&[decl, loop_inst]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, target, replacement);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_field_assignment_target() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let text_name = pool.intern_str("text");
    let pair = pool.anon_struct(&[(text_name, str_ty)]);
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        pair,
        ParamMode::Inout,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), pair, Span::EMPTY);
    let target = builder.field_access(read, 0, str_ty, Span::EMPTY);
    let replacement = builder.field_access(TirRef::param(0), 0, str_ty, Span::EMPTY);
    let value = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let assignment = builder.field_assign(target, value, str_ty, Span::EMPTY);
    let tir = builder.finish(&[assignment]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, target, replacement);
    assert_clean(&flow, &pool);
}

#[test]
fn same_typed_destructure_rebuild_preserves_cleanup() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, str_ty)]);
    let main = pool.intern_str("main");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let binding = test_declare(&mut builder, field, str_ty, false);
    let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
    let aggregate = builder.struct_lit(pair, &[(0, first)], Span::EMPTY);
    let other = builder.str_const(pool.intern_str("other"), str_ty, Span::EMPTY);
    let replacement = builder.struct_lit(pair, &[(0, other)], Span::EMPTY);
    let token = builder.field_access(aggregate, 0, str_ty, Span::EMPTY);
    let owner = builder.destructure(aggregate, &[(0, Some(binding), str_ty)], Span::EMPTY);
    let replacement_token = builder.field_access(replacement, 0, str_ty, Span::EMPTY);
    let other_stmt = builder.unary(TirTag::ExprStmt, pool.void(), replacement, Span::EMPTY);
    let mut tir = builder.finish(&[other_stmt, owner]);
    let owner_range = match tir.inst(owner).data {
        TirData::Extra(range) => range,
        _ => panic!("destructure must carry an extra payload"),
    };
    let replacement_range = ExtraRange {
        offset: tir.extra.len() as u32,
        len: owner_range.len,
    };
    let words = tir.extra[owner_range.as_range()].to_vec();
    tir.extra.extend_from_slice(&words);
    tir.extra[replacement_range.offset as usize] = replacement.raw();
    let flow = Flow::build(&tir, &pool);
    let flow = flow
        .transform()
        .replace_value(
            ValueId::from_tir(token),
            flow.values()
                .inst(ValueId::from_tir(replacement_token))
                .data,
        )
        .replace_value(
            ValueId::from_tir(owner),
            TirData::Extra(replacement_range).map_refs(ValueId::from_tir),
        )
        .finish(&pool)
        .expect("rebuilt token provenance must publish");
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_declaration_then_reseat_uses_current_home() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, true);
    let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, true, str_ty, first, Span::EMPTY);
    let second = builder.str_const(pool.intern_str("second"), str_ty, Span::EMPTY);
    let assignment = builder.assign(local, str_ty, second, Span::EMPTY);
    let replacement = builder.var_decl(local, true, str_ty, TirRef::param(0), Span::EMPTY);
    let tir = builder.finish(&[decl, assignment]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, decl, replacement);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    let home = flow.resolve(local).expect("destination home");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &sidecar, &pool)
        .expect("declaration reseat cleanup must resolve");
    assert_eq!(
        sidecar.free_on_reassign[assignment.index()],
        Some(ValueId::from_tir(decl)),
        "the old declaration value must be released before overwrite"
    );
    let replacement_releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| sidecar.drops[release.drop].target == second)
        .collect();
    assert!(
        !replacement_releases.is_empty(),
        "the replacement requires a planned release: {:?}",
        plan.releases
    );
    for release in replacement_releases {
        assert_eq!(
            release.storage,
            ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
        );
    }
}

fn range_bound_fixture(computed: bool) -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let int = pool.int();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let loop_var = test_declare(&mut builder, pool.intern_str("i"), int, true);
    let read = builder.var(BindingId::from_index(0), int, Span::EMPTY);
    let one = builder.int_const(1, int, Span::EMPTY);
    let start = if computed {
        builder.binary(TirTag::IAdd, int, read, one, Span::EMPTY)
    } else {
        read
    };
    let replacement = if computed {
        builder.binary(TirTag::IAdd, int, TirRef::param(0), one, Span::EMPTY)
    } else {
        TirRef::param(0)
    };
    let end = builder.int_const(2, int, Span::EMPTY);
    let break_inst = builder.break_stmt(pool.void(), Span::EMPTY);
    let target = builder.for_range(
        loop_var,
        start,
        end,
        &[break_inst],
        pool.void(),
        Span::EMPTY,
    );
    let replacement_loop = (!computed).then(|| {
        builder.for_range(
            loop_var,
            replacement,
            end,
            &[break_inst],
            pool.void(),
            Span::EMPTY,
        )
    });
    let tir = builder.finish(&[target]);
    let flow = Flow::build(&tir, &pool);
    let flow = if computed {
        flow.transform().replace_value(
            ValueId::from_tir(start),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
    } else {
        flow.transform().replace_value(
            ValueId::from_tir(target),
            flow.values()
                .inst(ValueId::from_tir(
                    replacement_loop.expect("replacement loop"),
                ))
                .data,
        )
    };
    let flow = flow
        .finish(&pool)
        .expect("direct range bounds must publish");
    (flow, pool)
}

fn assert_range_predicates(flow: &Flow) {
    let loop_inst = (1..flow.values().len() as u32)
        .map(ValueId::from_raw)
        .find(|&value| flow.values().inst(value).tag == TirTag::ForRange)
        .expect("for-range loop");
    let regions = FlowRegions::new(flow);
    assert!(!regions.may_return(loop_inst));
    assert!(!regions.normally_completing(loop_inst));
}

#[test]
fn direct_parameter_range_bound() {
    let (flow, pool) = range_bound_fixture(false);
    assert_range_predicates(&flow);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_computed_range_bound() {
    let (flow, pool) = range_bound_fixture(true);
    assert_range_predicates(&flow);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_range_bound_owned_reassignment() {
    let mut pool = InternPool::new();
    let int = pool.int();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("s"), str_ty, true);
    let initial = builder.str_const(pool.intern_str("initial"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, true, str_ty, initial, Span::EMPTY);
    let loop_var = test_declare(&mut builder, pool.intern_str("i"), int, true);
    let read = builder.var(BindingId::from_index(0), int, Span::EMPTY);
    let end = builder.int_const(2, int, Span::EMPTY);
    let replacement = builder.str_const(pool.intern_str("replacement"), str_ty, Span::EMPTY);
    let assignment = builder.assign(local, str_ty, replacement, Span::EMPTY);
    let break_inst = builder.break_stmt(pool.void(), Span::EMPTY);
    let target = builder.for_range(
        loop_var,
        read,
        end,
        &[assignment, break_inst],
        pool.void(),
        Span::EMPTY,
    );
    let replacement_loop = builder.for_range(
        loop_var,
        TirRef::param(0),
        end,
        &[assignment, break_inst],
        pool.void(),
        Span::EMPTY,
    );
    let tir = builder.finish(&[decl, target]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, target, replacement_loop);
    assert_range_predicates(&flow);
    assert_clean(&flow, &pool);
}

#[test]
fn direct_parameter_if_condition_is_rejected() {
    let mut pool = InternPool::new();
    let bool_ty = pool.bool_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        bool_ty,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let condition = builder.var(BindingId::from_index(0), bool_ty, Span::EMPTY);
    let target = builder.if_stmt(condition, &[], &[], None, pool.void(), Span::EMPTY);
    let replacement = builder.if_stmt(TirRef::param(0), &[], &[], None, pool.void(), Span::EMPTY);
    let tir = builder.finish(&[target]);
    let flow = Flow::build(&tir, &pool);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(&pool)
        .expect_err("direct If conditions are excluded by checked publication");
    assert_eq!(error, "Flow terminator condition does not match its IfStmt");
}

#[test]
fn direct_parameter_read_after_reassignment_uses_current_owner() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, false);
    let initial = builder.str_const(pool.intern_str("heap payload"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, false, str_ty, initial, Span::EMPTY);
    let read = builder.var(local, str_ty, Span::EMPTY);
    let assignment = builder.assign(BindingId::from_index(0), str_ty, read, Span::EMPTY);
    let parameter_read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let callee = pool.intern_str("take");
    let call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &[parameter_read],
        &[ParamMode::Move],
        pool.void(),
        Span::EMPTY,
    );
    let replacement = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &[TirRef::param(0)],
        &[ParamMode::Move],
        pool.void(),
        Span::EMPTY,
    );
    let tir = builder.finish(&[decl, assignment, call]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, call, replacement);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    let local_home = flow.resolve(local).expect("local home");
    assert!(
        sidecar
            .transfers
            .iter()
            .any(|transfer| transfer.source == local_home),
        "the direct parameter read must use the reassigned local owner: {:?}",
        sidecar.transfers
    );
}

#[test]
fn direct_parameter_concat_reassignment_records_consumed_lhs() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let suffix = builder.str_const(pool.intern_str(" suffix"), str_ty, Span::EMPTY);
    let concat = builder.binary(TirTag::StrConcat, str_ty, read, suffix, Span::EMPTY);
    let replacement = builder.binary(
        TirTag::StrConcat,
        str_ty,
        TirRef::param(0),
        suffix,
        Span::EMPTY,
    );
    let assignment = builder.assign(BindingId::from_index(0), str_ty, concat, Span::EMPTY);
    let tir = builder.finish(&[assignment]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, concat, replacement);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    assert_eq!(
        sidecar.consumed_concat_lhs[assignment.index()],
        Some(ValueId::from_tir(concat)),
        "direct parameter lhs must preserve consuming-concat classification: {:?}",
        sidecar.consumed_concat_lhs
    );
}

#[test]
fn direct_parameter_bound_slice_base() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let int = pool.int();
    let view = pool.str_view();
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let start = builder.int_const(0, int, Span::EMPTY);
    let end = builder.int_const(1, int, Span::EMPTY);
    let target = builder.slice(read, Some(start), Some(end), view, Span::EMPTY);
    let replacement = builder.slice(TirRef::param(0), Some(start), Some(end), view, Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), view, false);
    let decl = builder.var_decl(local, false, view, target, Span::EMPTY);
    let tir = builder.finish(&[decl]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, target, replacement);
    assert_clean(&flow, &pool);
}

#[test]
fn nested_by_move_tokens_are_available_on_continue_path() {
    let src = "enum Inner:\n\tBoth(str, str)\n\tEmpty\n\nenum Outer:\n\tBoth(Inner, str)\n\tEmpty\n\nfn main():\n\tmut i = 0\n\twhile i < 2:\n\t\ti += 1\n\t\touter = Outer.Both(Inner.Both(int_to_str(i) + \" inner\", int_to_str(i) + \" outer\"), int_to_str(i) + \" sibling\")\n\t\tmatch outer:\n\t\t\tBoth(inner, sibling):\n\t\t\t\tmatch inner:\n\t\t\t\t\tBoth(payload, other):\n\t\t\t\t\t\tif i == 1:\n\t\t\t\t\t\t\tcontinue\n\t\t\t\t\t\tprint(payload + \"\\n\")\n\t\t\t\t\t\tprint(other + \"\\n\")\n\t\t\t\t\t\tprint(sibling + \"\\n\")\n\t\t\t\t\tEmpty:\n\t\t\t\t\t\tprint(\"empty\\n\")\n\t\t\tEmpty:\n\t\t\t\tprint(\"empty\\n\")\n";
    let (diags, _sidecar, tirs, mut context) = check_src_full(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "nested token cleanup must be complete: {diags:?}"
    );
    let pool = context.pool_mut();
    let flow = build_flow(&tirs[0], pool);
    let continue_inst = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == TirTag::Continue)
        .expect("continue instruction");
    let regions = FlowRegions::new(&flow);
    let path = regions.path_to(ValueId::from_tir(continue_inst));
    let mut token_count = 0;
    for (owner, places) in flow.token_places_iter() {
        for &place in places {
            let ryo_core::flow::Place::Token { inst, .. } = flow.place(place) else {
                continue;
            };
            token_count += 1;
            assert!(
                path.contains(inst),
                "token {inst:?} owned by {owner:?} is missing from continue cleanup evidence: {path:?}"
            );
        }
    }
    assert_eq!(
        token_count, 4,
        "expected two tokens per nested match: {path:?}"
    );
}

#[test]
fn direct_parameter_declaration_conditional_reseat_storage() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let main = pool.intern_str("main");
    let params = vec![
        TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("p"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        ),
        TirParam::new(
            BindingId::from_index(1),
            pool.intern_str("take"),
            bool_ty,
            ParamMode::Borrow,
            Span::EMPTY,
        ),
    ];
    let mut builder = TirBuilder::new(main, params, pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, true);
    let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
    let decl = builder.var_decl(local, true, str_ty, first, Span::EMPTY);
    let replacement = builder.var_decl(local, true, str_ty, TirRef::param(0), Span::EMPTY);
    let second = builder.str_const(pool.intern_str("second"), str_ty, Span::EMPTY);
    let assignment = builder.assign(local, str_ty, second, Span::EMPTY);
    let condition = builder.var(BindingId::from_index(1), bool_ty, Span::EMPTY);
    let if_inst = builder.if_stmt(
        condition,
        &[assignment],
        &[],
        None,
        pool.void(),
        Span::EMPTY,
    );
    let read = builder.var(local, str_ty, Span::EMPTY);
    let callee = pool.intern_str("print");
    let print = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &[read],
        &[ParamMode::Borrow],
        pool.void(),
        Span::EMPTY,
    );
    let tir = builder.finish(&[decl, if_inst, print]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, decl, replacement);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    let home = flow.resolve(local).expect("destination home");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &sidecar, &pool)
        .expect("conditional declaration cleanup must resolve");
    assert_eq!(
        sidecar.free_on_reassign[assignment.index()],
        Some(ValueId::from_tir(decl)),
        "the replacement path must release the displaced declaration"
    );
    let final_release = plan
        .releases
        .iter()
        .find(|release| {
            let drop = &sidecar.drops[release.drop];
            drop.target == decl && drop.binding == Some(home)
        })
        .expect("a current-home release must cover the untouched and replacement paths");
    assert_eq!(
        final_release.storage,
        ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
    );
    let generations = ryo_core::flow::SeatAnalysis::analyze(&flow, &sidecar)
        .expect("conditional seat analysis")
        .release_generations_at(
            final_release.point,
            home,
            &sidecar.drops[final_release.drop],
        )
        .expect("conditional release generations");
    assert!(
        generations.contains(&ValueId::from_tir(decl))
            && generations.contains(&ValueId::from_tir(second)),
        "the final release must cover both conditional generations: {generations:?}"
    );
}

#[test]
fn conditional_direct_parameter_self_assignment_has_one_cleanup() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let main = pool.intern_str("main");
    let params = vec![
        TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("s"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        ),
        TirParam::new(
            BindingId::from_index(1),
            pool.intern_str("c"),
            bool_ty,
            ParamMode::Borrow,
            Span::EMPTY,
        ),
    ];
    let mut builder = TirBuilder::new(main, params, pool.void(), Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let assignment = builder.assign(BindingId::from_index(0), str_ty, read, Span::EMPTY);
    let replacement = builder.assign(
        BindingId::from_index(0),
        str_ty,
        TirRef::param(0),
        Span::EMPTY,
    );
    let condition = builder.var(BindingId::from_index(1), bool_ty, Span::EMPTY);
    let if_inst = builder.if_stmt(
        condition,
        &[assignment],
        &[],
        None,
        pool.void(),
        Span::EMPTY,
    );
    let tir = builder.finish(&[if_inst]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, assignment, replacement);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    if cfg!(debug_assertions) {
        assert_eq!(
            sidecar.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "both conditional paths must have exactly one parameter release: {sidecar:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &sidecar, &pool)
        .expect("conditional self-assignment cleanup");
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| sidecar.drops[release.drop].target == ValueId::param(0))
        .collect();
    assert_eq!(
        releases.len(),
        1,
        "self-assignment is a no-op on both paths and needs only the ordinary parameter release: {releases:?} / {:?}",
        sidecar.drops
    );
}

#[test]
fn direct_error_union_match_scrutinee_is_rejected() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let error_name = pool.intern_str("E");
    let error = pool.declare_error(ryo_core::declaration::DeclId::synthetic(0), error_name);
    pool.define_error(
        error,
        EnumVariantDef {
            name: error_name,
            kind: VariantKind::Unit,
            fields: vec![],
        },
    );
    let set = pool.error_set(&[error]);
    let union = pool.error_union(set, str_ty);
    let main = pool.intern_str("main");
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        union,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let error_value = builder.enum_lit(error, 0, false, &[], Span::EMPTY);
    let scrutinee = builder.error_union_coerce(error_value, union, Span::EMPTY);
    let target = builder.match_expr(
        scrutinee,
        pool.void(),
        &[ryo_core::tir::TypedMatchArm {
            span: Span::EMPTY,
            discriminant: ryo_core::tir::Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: ryo_core::tir::TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let replacement = builder.match_expr(
        TirRef::param(0),
        pool.void(),
        &[ryo_core::tir::TypedMatchArm {
            span: Span::EMPTY,
            discriminant: ryo_core::tir::Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: ryo_core::tir::TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let tir = builder.finish(&[target]);
    let flow = Flow::build(&tir, &pool);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(&pool)
        .expect_err("direct error-union match scrutinees are excluded");
    assert_eq!(error, "malformed Match payload");
}

#[test]
fn direct_parameter_call_read_is_not_dead_store() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let void = pool.void();
    let param = TirParam::new(
        BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], void, Span::EMPTY);
    let read = builder.var(BindingId::from_index(0), str_ty, Span::EMPTY);
    let call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[read],
        &[ParamMode::Borrow],
        void,
        Span::EMPTY,
    );
    let replacement = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[TirRef::param(0)],
        &[ParamMode::Borrow],
        void,
        Span::EMPTY,
    );
    let tir = builder.finish(&[call]);
    let flow = Flow::build(&tir, &pool);
    let flow = transformed(&flow, &pool, call, replacement);
    flow.require_available(&pool)
        .expect("direct parameter call must remain available");
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    let diags = sink.into_diags();
    assert!(
        diags.iter().all(|diag| diag.code != DiagCode::DeadStore),
        "a direct parameter operand is a real read, not W0001: {diags:?}"
    );
}
