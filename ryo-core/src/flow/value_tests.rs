use super::*;
use crate::declaration::DeclId;
use crate::tir::{ParamMode, TirBuilder, TirData, TirTag};
use crate::types::InternPool;

#[test]
fn values_decode_inline_and_wire_operands_without_tir() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("sum"),
        true,
        int,
        one,
        Span::EMPTY,
    );
    let read = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, read, two, Span::EMPTY);
    let callee = pool.intern_str("callee");
    let call = b.call(
        DeclId::NONE,
        callee,
        &[sum],
        &[ParamMode::Borrow],
        int,
        Span::EMPTY,
    );
    let tir = b.finish(&[decl, call]);

    let flow = Flow::build(&tir, &pool);
    drop(tir);
    let values = flow.values();
    assert_eq!(values.len(), 7);
    assert_eq!(
        values.var_decl_view(ValueId::from_tir(decl)).initializer,
        ValueId::from_tir(one)
    );
    let sum_id = ValueId::from_tir(sum);
    assert!(matches!(
        values.inst(sum_id).data,
        TirData::<ValueId>::BinOp { lhs, rhs } if lhs == ValueId::from_tir(read) && rhs == ValueId::from_tir(two)
    ));
    let call_id = ValueId::from_tir(call);
    let call_view = values.call_view(call_id);
    assert_eq!(call_view.args.at(0), sum_id);
    assert_eq!(call_view.modes.at(0), ParamMode::Borrow);
    let mut operands = Vec::new();
    values
        .walk_operands(call_id, &mut |value| {
            operands.push(value);
            Ok(())
        })
        .expect("call operands decode");
    assert_eq!(operands, vec![sum_id]);
    assert_eq!(values.source(sum_id), sum);
}

#[test]
fn enum_payload_operands_decode_as_flow_values() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let payload = b.int_const(7, int, Span::EMPTY);
    let literal = b.enum_lit(int, 3, true, &[(0, payload)], Span::EMPTY);
    let tir = b.finish(&[literal]);

    let values = ValueTable::from_tir(&tir);
    let view = values.enum_lit_view(ValueId::from_tir(literal));
    assert_eq!(view.variant_index, 3);
    assert_eq!(
        view.fields().collect::<Vec<_>>(),
        vec![(0, ValueId::from_tir(payload))]
    );
}

fn inout_call_fixture() -> (Tir, InternPool, TirRef) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let x = pool.intern_str("x");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(&mut b, x, true, int, one, Span::EMPTY);
    let binding = crate::tir::BindingId::from_index(0);
    let arg = b.var(binding, int, Span::EMPTY);
    let callee = pool.intern_str("callee");
    let call = b.call(
        DeclId::NONE,
        callee,
        &[arg],
        &[ParamMode::Inout],
        int,
        Span::EMPTY,
    );
    (b.finish(&[decl, call]), pool, arg)
}

#[test]
fn child_operand_walk_rejects_malformed_match_payload() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let body = b.int_const(1, int, Span::EMPTY);
    let match_ = b.match_expr(
        cond,
        int,
        &[crate::tir::TypedMatchArm {
            span: Span::EMPTY,
            discriminant: crate::tir::Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: crate::tir::TypedMatchBody::Expr(body),
        }],
        Span::EMPTY,
    );
    let ret = b.unary(TirTag::Return, int, match_, Span::EMPTY);
    let mut tir = b.finish(&[ret]);
    let range = match tir.inst(match_).data {
        TirData::Extra(range) => range,
        _ => unreachable!(),
    };
    let last = (range.offset + range.len - 1) as usize;
    tir.extra[last] = u32::MAX;
    let values = ValueTable::from_tir(&tir);

    let error = values
        .walk_child_operands(ValueId::from_tir(match_), &mut |_| Ok(()))
        .expect_err("malformed Match payloads must return Err instead of panicking");
    assert!(error.contains("Match arm"), "{error}");
}

#[test]
fn call_mutations_validate_after_tir_is_dropped() {
    let (tir, pool, _) = inout_call_fixture();
    let flow = Flow::build(&tir, &pool);
    drop(tir);
    flow.require_call_mutations(&pool).unwrap();
}

#[test]
fn require_bindings_rejects_values_from_an_older_typed_body() {
    let (mut tir, pool, arg) = inout_call_fixture();
    let mut flow = Flow::build(&tir, &pool);
    tir.instructions[arg.index()].data = TirData::Int(9);
    flow.source_stamp = tir.representation_stamp();
    flow.content_stamp = flow.representation_stamp();

    let error = flow
        .require_bindings(&tir, &pool)
        .expect_err("stale Flow values must not be refreshed from edited TIR");
    assert!(error.contains("value arena"), "{error}");
}

#[test]
fn call_mutations_reject_values_changed_after_publication() {
    let (tir, pool, arg) = inout_call_fixture();
    let mut flow = Flow::build(&tir, &pool);
    flow.values.instructions[arg.index()].data = TirData::Int(9);

    let error = flow
        .require_call_mutations(&pool)
        .expect_err("edited Flow values must fail the publication stamp");
    assert!(error.contains("changed after publication"), "{error}");
}
