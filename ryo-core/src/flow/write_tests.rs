use super::*;
use crate::ast::CompoundOp;
use crate::tir::{TirBuilder, TirTag};
use crate::types::InternPool;

fn assert_write_type_error(flow: &Flow, pool: &InternPool, target: TirRef, alternate: TirRef) {
    let alternate_id = ValueId::from_tir(alternate);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(alternate_id).data,
        )
        .finish(pool)
        .expect_err("write values must match their destination type");
    assert!(error.contains("type"), "{error}");
    assert!(
        error.contains(&format!("{:?}", ValueId::from_tir(target))),
        "{error}"
    );
}

fn string_statement(b: &mut TirBuilder, pool: &mut InternPool) -> (TirRef, TirRef) {
    let text = pool.intern_str("text");
    let value = b.str_const(text, pool.str_(), Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), value, Span::EMPTY);
    (value, statement)
}

#[test]
fn declaration_value_must_match_binding_type() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let initial = b.int_const(1, int, Span::EMPTY);
    let target = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("value"),
        true,
        int,
        initial,
        Span::EMPTY,
    );
    let (wrong, wrong_stmt) = string_statement(&mut b, &mut pool);
    let alternate = b.var_decl(
        crate::tir::BindingId::from_index(0),
        true,
        int,
        wrong,
        Span::EMPTY,
    );
    let tir = b.finish(&[wrong_stmt, target]);
    let flow = Flow::build(&tir, &pool);

    assert_write_type_error(&flow, &pool, target, alternate);
}

#[test]
fn assignment_value_must_match_binding_type() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let initial = b.int_const(1, int, Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("value"),
        true,
        int,
        initial,
        Span::EMPTY,
    );
    let replacement = b.int_const(2, int, Span::EMPTY);
    let target = b.assign(
        crate::tir::BindingId::from_index(0),
        int,
        replacement,
        Span::EMPTY,
    );
    let (wrong, wrong_stmt) = string_statement(&mut b, &mut pool);
    let alternate = b.assign(
        crate::tir::BindingId::from_index(0),
        int,
        wrong,
        Span::EMPTY,
    );
    let tir = b.finish(&[decl, wrong_stmt, target]);
    let flow = Flow::build(&tir, &pool);

    assert_write_type_error(&flow, &pool, target, alternate);
}

#[test]
fn compound_assignment_value_must_match_binding_type() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let initial = b.int_const(1, int, Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("value"),
        true,
        int,
        initial,
        Span::EMPTY,
    );
    let increment = b.int_const(2, int, Span::EMPTY);
    let target = b.compound_assign(
        crate::tir::BindingId::from_index(0),
        CompoundOp::Add,
        int,
        increment,
        Span::EMPTY,
    );
    let (wrong, wrong_stmt) = string_statement(&mut b, &mut pool);
    let alternate = b.compound_assign(
        crate::tir::BindingId::from_index(0),
        CompoundOp::Add,
        int,
        wrong,
        Span::EMPTY,
    );
    let tir = b.finish(&[decl, wrong_stmt, target]);
    let flow = Flow::build(&tir, &pool);

    assert_write_type_error(&flow, &pool, target, alternate);
}

#[test]
fn field_assignment_value_must_match_field_type() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let initial = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, initial)], Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("owner"),
        true,
        pair,
        aggregate,
        Span::EMPTY,
    );
    let owner = b.var(crate::tir::BindingId::from_index(0), pair, Span::EMPTY);
    let target_field = b.field_access(owner, 0, int, Span::EMPTY);
    let replacement = b.int_const(2, int, Span::EMPTY);
    let target = b.field_assign(target_field, replacement, int, Span::EMPTY);
    let (wrong, wrong_stmt) = string_statement(&mut b, &mut pool);
    let alternate = b.field_assign(target_field, wrong, int, Span::EMPTY);
    let tir = b.finish(&[decl, wrong_stmt, target]);
    let flow = Flow::build(&tir, &pool);

    assert_write_type_error(&flow, &pool, target, alternate);
}

#[test]
fn compound_field_assignment_value_must_match_field_type() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let initial = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, initial)], Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("owner"),
        true,
        pair,
        aggregate,
        Span::EMPTY,
    );
    let owner = b.var(crate::tir::BindingId::from_index(0), pair, Span::EMPTY);
    let target_field = b.field_access(owner, 0, int, Span::EMPTY);
    let increment = b.int_const(2, int, Span::EMPTY);
    let target =
        b.compound_field_assign(target_field, CompoundOp::Add, int, increment, Span::EMPTY);
    let (wrong, wrong_stmt) = string_statement(&mut b, &mut pool);
    let alternate = b.compound_field_assign(target_field, CompoundOp::Add, int, wrong, Span::EMPTY);
    let tir = b.finish(&[decl, wrong_stmt, target]);
    let flow = Flow::build(&tir, &pool);

    assert_write_type_error(&flow, &pool, target, alternate);
}
