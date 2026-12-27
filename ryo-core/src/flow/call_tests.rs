use super::*;
use crate::declaration::DeclId;
use crate::tir::{ParamMode, TirBuilder, TirTag};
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
