use super::*;
use crate::tir::{
    Discriminant, ParamMode, TirBuilder, TirData, TirParam, TirTag, TypedMatchArm, TypedMatchBody,
};
use crate::types::InternPool;

fn sum_fixture() -> (Flow, InternPool, TirRef, TirRef) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, one, two, Span::EMPTY);
    let other = b.int_const(4, int, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, other, Span::EMPTY);
    let tir = b.finish(&[sum, ret]);
    (Flow::build(&tir, &pool), pool, sum, other)
}

fn join_fixture() -> (Flow, InternPool, TirRef, TirRef, TirRef) {
    join_fixture_with_params(Vec::new())
}

fn join_fixture_with_params(params: Vec<TirParam>) -> (Flow, InternPool, TirRef, TirRef, TirRef) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, params, int, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let match_ = b.match_expr(
        cond,
        int,
        &[
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(one),
            },
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(two),
            },
        ],
        Span::EMPTY,
    );
    let ret = b.unary(TirTag::Return, int, match_, Span::EMPTY);
    let tir = b.finish(&[ret]);
    let flow = Flow::build(&tir, &pool);
    assert_eq!(flow.blocks.len(), 4);
    (flow, pool, cond, one, two)
}

#[test]
fn multiple_uses_verify_when_value_dominates_use() {
    let (flow, pool, sum, other) = sum_fixture();
    let sum_id = ValueId::from_tir(sum);
    let other_id = ValueId::from_tir(other);
    let updated = flow
        .transform()
        .replace_value(
            other_id,
            TirData::BinOp {
                lhs: sum_id,
                rhs: sum_id,
            },
        )
        .finish(&pool)
        .expect("multiple uses are available");
    updated.require_available(&pool).unwrap();
}

#[test]
fn self_dependent_replacement_preserves_previous_body() {
    let (flow, pool, sum, _) = sum_fixture();
    let sum_id = ValueId::from_tir(sum);
    let error = flow
        .transform()
        .replace_value(
            sum_id,
            TirData::BinOp {
                lhs: sum_id,
                rhs: sum_id,
            },
        )
        .finish(&pool)
        .expect_err("a value is unavailable in its own definition");
    assert!(error.contains("unavailable"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn missing_join_argument_preserves_previous_body() {
    let (flow, pool, ..) = join_fixture();
    let error = flow
        .transform()
        .remove_join_argument(0)
        .finish(&pool)
        .expect_err("missing join argument");
    assert!(error.contains("join argument"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn join_argument_must_be_available_on_its_source_edge() {
    let (flow, pool, _, _, two) = join_fixture();
    let error = flow
        .transform()
        .replace_join_argument(0, ValueId::from_tir(two))
        .finish(&pool)
        .expect_err("the other arm's value is unavailable");
    assert!(error.contains("unavailable"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn join_argument_must_match_the_result_type() {
    let (flow, pool, cond, _, _) = join_fixture();
    let error = flow
        .transform()
        .replace_join_argument(0, ValueId::from_tir(cond))
        .finish(&pool)
        .expect_err("bool is incompatible with the int result");
    assert!(error.contains("type"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn renumbered_blocks_preserve_availability() {
    let (flow, pool, ..) = join_fixture();
    let renumbered = flow
        .transform()
        .renumber_blocks(&[2, 0, 1, 3])
        .finish(&pool)
        .expect("block renumbering preserves executable identity");
    renumbered.require_available(&pool).unwrap();
    flow.require_available(&pool).unwrap();
}

#[test]
fn steps_use_flow_value_identity() {
    let (flow, ..) = sum_fixture();
    let step = flow.block_steps(flow.entry)[0];
    let _: ValueId = step.inst;
}

#[test]
fn terminators_and_places_use_flow_value_identity() {
    let (flow, ..) = join_fixture();
    let Terminator::Switch {
        match_inst,
        scrutinee,
        ..
    } = flow.term(flow.entry)
    else {
        panic!("match fixture must dispatch with a switch")
    };
    let _: ValueId = *match_inst;
    let _: ValueId = *scrutinee;
    let producer = flow
        .places
        .iter()
        .find_map(|place| match place {
            Place::MatchResult { match_inst, .. } => Some(*match_inst),
            _ => None,
        })
        .expect("match result place");
    let _: ValueId = producer;
}

#[test]
fn try_build_rejects_an_incompatible_join() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let match_ = b.match_expr(
        cond,
        int,
        &[
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(one),
            },
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(two),
            },
        ],
        Span::EMPTY,
    );
    let tir = b.with_layout_context(&pool).finish(&[match_]);

    let error = Flow::try_build(&tir, &pool).expect_err("incompatible input must fail");
    assert!(error.contains("type"), "{error}");
}

fn two_local_fixture(mode: ParamMode) -> (Flow, InternPool, TirRef, crate::tir::BindingId) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let first_decl =
        crate::tir::test_bindings::var_decl(&mut b, first, true, int, one, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let second_decl =
        crate::tir::test_bindings::var_decl(&mut b, second, true, int, two, Span::EMPTY);
    let second_id = crate::tir::BindingId::from_index(1);
    let arg = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let callee = pool.intern_str("callee");
    let call = b.call(
        crate::declaration::DeclId::NONE,
        callee,
        &[arg],
        &[mode],
        int,
        Span::EMPTY,
    );
    let tir = b.finish(&[first_decl, second_decl, call]);
    (Flow::build(&tir, &pool), pool, arg, second_id)
}

#[test]
fn transformation_rejects_stale_read_facts() {
    let (flow, pool, arg, second) = two_local_fixture(ParamMode::Borrow);
    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(arg), TirData::Var(second))
        .finish(&pool)
        .expect_err("the read place must match the rewritten binding");
    assert!(error.contains("read"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn transformation_rejects_stale_inout_mutations() {
    let (flow, pool, arg, second) = two_local_fixture(ParamMode::Inout);
    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(arg), TirData::Var(second))
        .finish(&pool)
        .expect_err("the inout mutation place must match the rewritten binding");
    assert!(error.contains("mutation"), "{error}");
    flow.require_available(&pool).unwrap();
}

fn int_parameter(pool: &mut InternPool) -> TirParam {
    TirParam::new(
        crate::tir::BindingId::from_index(0),
        pool.intern_str("x"),
        pool.int(),
        ParamMode::Borrow,
        Span::EMPTY,
    )
}

#[test]
fn parameter_join_argument_uses_parameter_type() {
    let mut pool = InternPool::new();
    let param = int_parameter(&mut pool);
    let (flow, pool, ..) = join_fixture_with_params(vec![param]);
    flow.transform()
        .replace_join_argument(0, ValueId::param(0))
        .finish(&pool)
        .expect("an integer parameter is a valid join argument");
}

#[test]
fn mistyped_parameter_join_argument_is_rejected() {
    let mut pool = InternPool::new();
    let param = TirParam::new(
        crate::tir::BindingId::from_index(0),
        pool.intern_str("x"),
        pool.str_(),
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let (flow, pool, ..) = join_fixture_with_params(vec![param]);
    let error = flow
        .transform()
        .replace_join_argument(0, ValueId::param(0))
        .finish(&pool)
        .expect_err("a string parameter is incompatible with the integer join");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn out_of_range_parameter_join_argument_is_rejected() {
    let (flow, pool, ..) = join_fixture();
    let error = flow
        .transform()
        .replace_join_argument(0, ValueId::param(99))
        .finish(&pool)
        .expect_err("an unknown parameter must fail without panicking");
    assert!(error.contains("parameter"), "{error}");
}

#[test]
fn renumbering_preserves_explicit_forward_order() {
    let (flow, pool, ..) = join_fixture();
    let renumbered = flow
        .transform()
        .renumber_blocks(&[2, 0, 1, 3])
        .finish(&pool)
        .expect("valid renumbering");
    assert_eq!(
        renumbered.forward_order().collect::<Vec<_>>(),
        vec![BlockId(1), BlockId(2), BlockId(0), BlockId(3)]
    );
}

#[test]
fn backend_validation_rejects_transformed_execution() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let five = b.int_const(5, int, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, five, Span::EMPTY);
    let tir = b.finish(&[ret]);
    let flow = Flow::build(&tir, &pool);
    let transformed = flow
        .transform()
        .replace_value(ValueId::from_tir(five), TirData::Int(9))
        .finish(&pool)
        .expect("the transformed value is available");

    transformed
        .require_bindings(&tir, &pool)
        .expect_err("TIR-backed consumers must not execute transformed operations");
}

#[test]
fn projection_with_unknown_parameter_is_rejected_without_panicking() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let value = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, value)], Span::EMPTY);
    let access = b.field_access(aggregate, 0, int, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), access, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(access),
            TirData::FieldAccess {
                object: ValueId::param(99),
                field_index: 0,
            },
        )
        .finish(&pool)
        .expect_err("an unknown projection parameter must fail without panicking");
    assert!(error.contains("parameter"), "{error}");
}

#[test]
fn inout_projection_with_unknown_parameter_is_rejected_without_panicking() {
    let (flow, pool, arg, _) = two_local_fixture(ParamMode::Inout);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(arg),
            TirData::FieldAccess {
                object: ValueId::param(99),
                field_index: 0,
            },
        )
        .finish(&pool)
        .expect_err("an unknown inout projection parameter must fail without panicking");
    assert!(
        error.contains("read") || error.contains("mutation"),
        "{error}"
    );
}
