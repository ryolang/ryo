use super::*;
use crate::declaration::DeclId;
use crate::tir::{ParamMode, TirBuilder, TirData, TirTag};
use crate::types::InternPool;

fn call_statement(
    b: &mut TirBuilder,
    name: crate::types::StringId,
    args: &[TirRef],
    result: crate::types::TypeId,
    void: crate::types::TypeId,
) -> (TirRef, TirRef) {
    let call = b.call(
        DeclId::NONE,
        name,
        args,
        &[ParamMode::Borrow; 8][..args.len()],
        result,
        Span::EMPTY,
    );
    let statement = b.unary(TirTag::ExprStmt, void, call, Span::EMPTY);
    (call, statement)
}

#[test]
fn call_signatures_reject_callee_changes() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let (other, other_stmt) = call_statement(
        &mut b,
        pool.intern_str("text"),
        &[],
        pool.str_(),
        pool.void(),
    );
    let (target, target_stmt) = call_statement(
        &mut b,
        pool.intern_str("number"),
        &[],
        pool.int(),
        pool.void(),
    );
    let tir = b.finish(&[other_stmt, target_stmt]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(other)).data,
        )
        .finish(&pool)
        .expect_err("callee changes require declaration-aware signature validation");
    assert!(error.contains("signature"), "{error}");

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(target), TirData::Int(0))
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(other)).data,
        )
        .finish(&pool)
        .expect_err("an intermediate payload cannot bypass signature preservation");
    assert!(error.contains("signature"), "{error}");
}

#[test]
fn call_signatures_reject_argument_type_changes() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let callee = pool.intern_str("callee");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let text = pool.intern_str("text");
    let text = b.str_const(text, pool.str_(), Span::EMPTY);
    let (other, other_stmt) = call_statement(&mut b, callee, &[text], pool.int(), pool.void());
    let integer = b.int_const(1, pool.int(), Span::EMPTY);
    let (target, target_stmt) = call_statement(&mut b, callee, &[integer], pool.int(), pool.void());
    let tir = b.finish(&[other_stmt, target_stmt]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(other)).data,
        )
        .finish(&pool)
        .expect_err("argument types must preserve the call signature");
    assert!(error.contains("signature"), "{error}");
}

#[test]
fn call_signatures_allow_same_typed_replacements() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let callee = pool.intern_str("callee");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first = b.int_const(1, pool.int(), Span::EMPTY);
    let (other, other_stmt) = call_statement(&mut b, callee, &[first], pool.int(), pool.void());
    let second = b.int_const(2, pool.int(), Span::EMPTY);
    let (target, target_stmt) = call_statement(&mut b, callee, &[second], pool.int(), pool.void());
    let tir = b.finish(&[other_stmt, target_stmt]);
    let flow = Flow::build(&tir, &pool);

    flow.transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(other)).data,
        )
        .finish(&pool)
        .expect("same-callee, same-argument-type replacements preserve the signature");
}

#[test]
fn mutating_and_borrow_call_replacements_reject_callee_changes() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let text = b.str_const(pool.intern_str("text"), str_ty, Span::EMPTY);
    let local = crate::tir::test_bindings::declare(&mut b, pool.intern_str("local"), str_ty, true);
    let declaration = b.var_decl(local, true, str_ty, text, Span::EMPTY);
    let push_arg = b.var(local, str_ty, Span::EMPTY);
    let suffix = b.str_const(pool.intern_str("suffix"), str_ty, Span::EMPTY);
    let push = b.call(
        DeclId::NONE,
        pool.intern_str("str_push"),
        &[push_arg, suffix],
        &[ParamMode::Borrow, ParamMode::Borrow],
        str_ty,
        Span::EMPTY,
    );
    let push_stmt = b.unary(TirTag::ExprStmt, pool.void(), push, Span::EMPTY);
    let print_arg = b.var(local, str_ty, Span::EMPTY);
    let print = b.call(
        DeclId::NONE,
        pool.intern_str("print"),
        &[print_arg],
        &[ParamMode::Borrow],
        pool.void(),
        Span::EMPTY,
    );
    let print_stmt = b.unary(TirTag::ExprStmt, pool.void(), print, Span::EMPTY);
    let tir = b.finish(&[declaration, push_stmt, print_stmt]);
    let flow = Flow::build(&tir, &pool);

    for (target, replacement) in [(push, print), (print, push)] {
        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(target),
                flow.values.inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect_err("mutating and ordinary callees cannot exchange mutation behavior");
        assert!(error.contains("signature"), "{error}");
    }
}

#[test]
fn call_replacements_reject_inout_borrow_mode_changes() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let callee = pool.intern_str("callee");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let initial = b.int_const(1, int, Span::EMPTY);
    let declaration = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("value"),
        true,
        int,
        initial,
        Span::EMPTY,
    );
    let inout_arg = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let inout_call = b.call(
        DeclId::NONE,
        callee,
        &[inout_arg],
        &[ParamMode::Inout],
        pool.void(),
        Span::EMPTY,
    );
    let inout_stmt = b.unary(TirTag::ExprStmt, pool.void(), inout_call, Span::EMPTY);
    let borrow_arg = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let borrow_call = b.call(
        DeclId::NONE,
        callee,
        &[borrow_arg],
        &[ParamMode::Borrow],
        pool.void(),
        Span::EMPTY,
    );
    let borrow_stmt = b.unary(TirTag::ExprStmt, pool.void(), borrow_call, Span::EMPTY);
    let tir = b.finish(&[declaration, inout_stmt, borrow_stmt]);
    let flow = Flow::build(&tir, &pool);

    for (target, replacement) in [(inout_call, borrow_call), (borrow_call, inout_call)] {
        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(target),
                flow.values.inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect_err("inout and borrow modes cannot exchange mutation behavior");
        assert!(error.contains("signature"), "{error}");
    }
}

#[test]
fn inout_call_replacement_rebuilds_mutation_storage() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let callee = pool.intern_str("callee");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first_value = b.int_const(1, int, Span::EMPTY);
    let first_decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("first"),
        true,
        int,
        first_value,
        Span::EMPTY,
    );
    let second_value = b.int_const(2, int, Span::EMPTY);
    let second_decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("second"),
        true,
        int,
        second_value,
        Span::EMPTY,
    );
    let second_arg = b.var(crate::tir::BindingId::from_index(1), int, Span::EMPTY);
    let other = b.call(
        DeclId::NONE,
        callee,
        &[second_arg],
        &[ParamMode::Inout],
        pool.void(),
        Span::EMPTY,
    );
    let other_stmt = b.unary(TirTag::ExprStmt, pool.void(), other, Span::EMPTY);
    let first_arg = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let target = b.call(
        DeclId::NONE,
        callee,
        &[first_arg],
        &[ParamMode::Inout],
        pool.void(),
        Span::EMPTY,
    );
    let target_stmt = b.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
    let tir = b.finish(&[first_decl, second_decl, other_stmt, target_stmt]);
    let flow = Flow::build(&tir, &pool);

    let first_place = flow.resolve(crate::tir::BindingId::from_index(0)).unwrap();
    let second_place = flow.resolve(crate::tir::BindingId::from_index(1)).unwrap();
    let updated = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(other)).data,
        )
        .finish(&pool)
        .expect("the rewritten inout argument has available storage");
    let target_step = updated.step_of(target).expect("rewritten call step");
    assert_eq!(
        updated.mutations(&target_step.facts).collect::<Vec<_>>(),
        vec![second_place]
    );
    let original_step = flow.step_of(target).expect("original call step");
    assert_eq!(
        flow.mutations(&original_step.facts).collect::<Vec<_>>(),
        vec![first_place]
    );
}
