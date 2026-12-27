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
    let three = b.int_const(3, int, Span::EMPTY);
    let four = b.int_const(4, int, Span::EMPTY);
    let other = b.binary(TirTag::IAdd, int, three, four, Span::EMPTY);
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
        error.contains("read") || error.contains("mutation") || error.contains("payload"),
        "{error}"
    );
}

#[test]
fn malformed_call_replacement_is_rejected_without_panicking() {
    let (flow, pool, _, _) = two_local_fixture(ParamMode::Inout);
    let call = flow
        .steps
        .iter()
        .find(|step| flow.values.inst(step.inst).tag == TirTag::Call)
        .expect("call step")
        .inst;
    let error = flow
        .transform()
        .replace_value(call, TirData::Int(9))
        .finish(&pool)
        .expect_err("a call with a non-payload body must fail without panicking");
    assert!(error.contains("payload"), "{error}");
}

#[test]
fn field_projection_checks_the_selected_field() {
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
                object: ValueId::from_tir(aggregate),
                field_index: 1,
            },
        )
        .finish(&pool)
        .expect_err("a one-field struct rejects field index one");
    assert!(error.contains("field"), "{error}");
}

#[test]
fn assignment_write_identity_is_checked() {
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
    let three = b.int_const(3, int, Span::EMPTY);
    let first_assign = b.assign(
        crate::tir::BindingId::from_index(0),
        int,
        three,
        Span::EMPTY,
    );
    let four = b.int_const(4, int, Span::EMPTY);
    let second_assign = b.assign(crate::tir::BindingId::from_index(1), int, four, Span::EMPTY);
    let tir = b.finish(&[first_decl, second_decl, first_assign, second_assign]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(second_assign),
            flow.values.inst(ValueId::from_tir(first_assign)).data,
        )
        .finish(&pool)
        .expect_err("the assignment target must match its write fact");
    assert!(error.contains("write"), "{error}");
}

#[test]
fn slice_base_change_preserves_owner_validation() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first_value = b.str_const(first, str_ty, Span::EMPTY);
    let first_decl =
        crate::tir::test_bindings::var_decl(&mut b, first, true, str_ty, first_value, Span::EMPTY);
    let second_value = b.str_const(second, str_ty, Span::EMPTY);
    let second_decl = crate::tir::test_bindings::var_decl(
        &mut b,
        second,
        true,
        str_ty,
        second_value,
        Span::EMPTY,
    );
    let first_var = b.var(crate::tir::BindingId::from_index(0), str_ty, Span::EMPTY);
    let second_var = b.var(crate::tir::BindingId::from_index(1), str_ty, Span::EMPTY);
    let first_use = b.unary(TirTag::ExprStmt, pool.void(), first_var, Span::EMPTY);
    let slice = b.slice(second_var, None, None, pool.str_view(), Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), slice, Span::EMPTY);
    let tir = b.finish(&[first_decl, second_decl, first_use, statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(slice),
            TirData::Slice {
                base: ValueId::from_tir(first_var),
                start: None,
                end: None,
            },
        )
        .finish(&pool)
        .expect_err("the view must protect the rewritten base");
    assert!(error.contains("view"), "{error}");
}

#[test]
fn slice_bounds_must_be_int_when_present() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let flag = TirParam::new(
        crate::tir::BindingId::from_index(0),
        pool.intern_str("flag"),
        pool.bool_(),
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut b = TirBuilder::new(main, vec![flag], pool.void(), Span::EMPTY);
    let text = pool.intern_str("text");
    let value = b.str_const(text, pool.str_(), Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("owner"),
        false,
        pool.str_(),
        value,
        Span::EMPTY,
    );
    let base = b.var(
        crate::tir::BindingId::from_index(1),
        pool.str_(),
        Span::EMPTY,
    );
    let slice = b.slice(base, None, None, pool.str_view(), Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), slice, Span::EMPTY);
    let tir = b.finish(&[decl, statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(slice),
            TirData::Slice {
                base: ValueId::from_tir(base),
                start: Some(ValueId::param(0)),
                end: None,
            },
        )
        .finish(&pool)
        .expect_err("a Boolean slice start is invalid");
    assert!(error.contains("type"), "{error}");

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(slice),
            TirData::Slice {
                base: ValueId::from_tir(base),
                start: None,
                end: Some(ValueId::param(0)),
            },
        )
        .finish(&pool)
        .expect_err("a Boolean slice end is invalid");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn slice_base_and_result_types_must_match() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let text = pool.intern_str("text");
    let count = pool.intern_str("count");
    let pair = pool.anon_struct(&[(text, pool.str_()), (count, pool.int())]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let text_value = b.str_const(text, pool.str_(), Span::EMPTY);
    let count_value = b.int_const(1, pool.int(), Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, text_value), (1, count_value)], Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("owner"),
        false,
        pair,
        aggregate,
        Span::EMPTY,
    );
    let binding = crate::tir::BindingId::from_index(0);
    let count_owner = b.var(binding, pair, Span::EMPTY);
    let count_access = b.field_access(count_owner, 1, pool.int(), Span::EMPTY);
    let count_stmt = b.unary(TirTag::ExprStmt, pool.void(), count_access, Span::EMPTY);
    let text_owner = b.var(binding, pair, Span::EMPTY);
    let text_access = b.field_access(text_owner, 0, pool.str_(), Span::EMPTY);
    let slice = b.slice(text_access, None, None, pool.str_view(), Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), slice, Span::EMPTY);
    let tir = b.finish(&[decl, count_stmt, statement]);
    let flow = Flow::build(&tir, &pool);
    flow.require_available(&pool).unwrap();

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(slice),
            TirData::Slice {
                base: ValueId::from_tir(count_access),
                start: None,
                end: None,
            },
        )
        .finish(&pool)
        .expect_err("an integer field cannot become a string slice");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn replacement_payload_must_match_instruction_tag() {
    let (flow, pool, _, other) = sum_fixture();
    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(other), TirData::Int(0))
        .finish(&pool)
        .expect_err("binary data must remain on a binary instruction");
    assert!(error.contains("payload"), "{error}");
}

fn noncopy_token_fixture(destructure: bool) -> (Flow, InternPool, TirRef, TirRef) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, str_ty)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let binding = b.register_binding(crate::tir::BindingInfo::new(
        field,
        str_ty,
        crate::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        crate::tir::ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let value = b.str_const(field, str_ty, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, value)], Span::EMPTY);
    let token = b.field_access(aggregate, 0, str_ty, Span::EMPTY);
    let owner = if destructure {
        b.destructure(aggregate, &[(0, Some(binding), str_ty)], Span::EMPTY)
    } else {
        b.match_expr(
            aggregate,
            pool.void(),
            &[TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Wildcard,
                bindings: &[crate::tir::MatchBinding {
                    field_index: 0,
                    id: binding,
                    ty: str_ty,
                }],
                guards: &[],
                body: TypedMatchBody::Stmts(&[]),
            }],
            Span::EMPTY,
        )
    };
    let tir = b.finish(&[owner]);
    (Flow::build(&tir, &pool), pool, token, aggregate)
}

#[test]
fn match_owner_token_checks_the_selected_field() {
    let (flow, pool, token, aggregate) = noncopy_token_fixture(false);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(token),
            TirData::FieldAccess {
                object: ValueId::from_tir(aggregate),
                field_index: 1,
            },
        )
        .finish(&pool)
        .expect_err("match owner tokens validate their selected field");
    assert!(error.contains("field"), "{error}");
}

#[test]
fn destructure_owner_token_checks_the_selected_field() {
    let (flow, pool, token, aggregate) = noncopy_token_fixture(true);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(token),
            TirData::FieldAccess {
                object: ValueId::from_tir(aggregate),
                field_index: 1,
            },
        )
        .finish(&pool)
        .expect_err("destructure owner tokens validate their selected field");
    assert!(error.contains("field"), "{error}");
}

#[test]
fn compatible_projection_types_are_accepted() {
    let mut pool = InternPool::new();
    let error_name = pool.intern_str("Problem");
    let member = pool.declare_error(crate::declaration::DeclId::synthetic(0), error_name);
    pool.define_error(
        member,
        crate::types::EnumVariantDef {
            name: error_name,
            kind: crate::types::VariantKind::Unit,
            fields: Vec::new(),
        },
    );
    let first = pool.error_family(crate::declaration::DeclId::synthetic(1), &[member]);
    let second = pool.error_family(crate::declaration::DeclId::synthetic(2), &[member]);
    assert_ne!(first, second);
    assert!(pool.compatible(first, second));

    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, first)]);
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY).with_layout_context(&pool);
    let value = b.enum_lit(first, 0, false, &[], Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, value)], Span::EMPTY);
    let access = b.field_access(aggregate, 0, second, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), access, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);
    flow.require_available(&pool)
        .expect("compatible field and result types do not need identical IDs");
}

#[test]
fn flow_match_arm_body_uses_value_identity() {
    let (flow, ..) = join_fixture();
    let Terminator::Switch { match_inst, .. } = flow.term(flow.entry) else {
        panic!("match fixture must have a switch")
    };
    let view = flow.values.match_view(*match_inst).unwrap();
    let _: crate::tir::MatchBodyView<'_, ValueId> = view.arm(0).body;
}

#[test]
fn destructure_token_must_match_its_plan_entry() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let pair = pool.anon_struct(&[(first, str_ty), (second, str_ty)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let binding = b.register_binding(crate::tir::BindingInfo::new(
        first,
        str_ty,
        crate::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        crate::tir::ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let first_value = b.str_const(first, str_ty, Span::EMPTY);
    let second_value = b.str_const(second, str_ty, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, first_value), (1, second_value)], Span::EMPTY);
    let token = b.field_access(aggregate, 0, str_ty, Span::EMPTY);
    let destructure = b.destructure(aggregate, &[(0, Some(binding), str_ty)], Span::EMPTY);
    let tir = b.finish(&[destructure]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(token),
            TirData::FieldAccess {
                object: ValueId::from_tir(aggregate),
                field_index: 1,
            },
        )
        .finish(&pool)
        .expect_err("the token must match its destructure plan entry");
    assert!(
        error.contains("field") || error.contains("binding"),
        "{error}"
    );
}

#[test]
fn truncated_match_payload_is_rejected_without_panicking() {
    let (flow, pool, ..) = join_fixture();
    let Terminator::Switch { match_inst, .. } = *flow.term(flow.entry) else {
        panic!("match fixture must have a switch")
    };
    let range = match flow.values.inst(match_inst).data {
        TirData::Extra(range) => range,
        _ => unreachable!(),
    };
    let error = flow
        .transform()
        .replace_value(
            match_inst,
            TirData::Extra(ExtraRange {
                offset: range.offset,
                len: 3,
            }),
        )
        .finish(&pool)
        .expect_err("a truncated match arm must fail without panicking");
    assert!(error.contains("Match arm"), "{error}");
}

#[test]
fn structural_payload_shape_is_checked() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let cond = b.bool_const(true, bool_ty, Span::EMPTY);
    let if_stmt = b.if_stmt(cond, &[], &[], None, pool.void(), Span::EMPTY);
    let tir = b.finish(&[if_stmt]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(if_stmt), TirData::Int(0))
        .finish(&pool)
        .expect_err("structural payloads retain their wire shape");
    assert!(error.contains("payload"), "{error}");
}

#[test]
fn join_marker_payload_shape_is_checked() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let lhs = b.bool_const(true, bool_ty, Span::EMPTY);
    let rhs = b.bool_const(false, bool_ty, Span::EMPTY);
    let and = b.binary(TirTag::BoolAnd, bool_ty, lhs, rhs, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), and, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(and), TirData::Int(0))
        .finish(&pool)
        .expect_err("join markers retain their logical payload shape");
    assert!(error.contains("payload"), "{error}");
}

#[test]
fn out_of_range_short_circuit_source_is_rejected_without_panicking() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let lhs = b.bool_const(true, bool_ty, Span::EMPTY);
    let rhs = b.bool_const(false, bool_ty, Span::EMPTY);
    let and = b.binary(TirTag::BoolAnd, bool_ty, lhs, rhs, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), and, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);
    let mut edited = flow;
    edited.join_args[0].source = BlockId(u32::MAX);

    let error = edited
        .transform()
        .finish(&pool)
        .expect_err("an out-of-range join source must fail without panicking");
    assert!(error.contains("out of bounds"), "{error}");
}

#[test]
fn out_of_range_switch_join_is_rejected_without_panicking() {
    let (flow, pool, ..) = join_fixture();
    let mut edited = flow;
    for term in &mut edited.terms {
        if let Terminator::Switch { join, .. } = term {
            *join = Some(BlockId(u32::MAX));
        }
    }

    let error = edited
        .transform()
        .finish(&pool)
        .expect_err("an out-of-range switch join must fail without panicking");
    assert!(error.contains("out of bounds"), "{error}");
}

#[test]
fn short_circuit_condition_must_match_join_lhs() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let lhs = b.bool_const(true, bool_ty, Span::EMPTY);
    let rhs = b.bool_const(true, bool_ty, Span::EMPTY);
    let and = b.binary(TirTag::BoolAnd, bool_ty, lhs, rhs, Span::EMPTY);
    let replacement = b.bool_const(false, bool_ty, Span::EMPTY);
    let use_replacement = b.unary(TirTag::ExprStmt, pool.void(), replacement, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), and, Span::EMPTY);
    let tir = b.finish(&[use_replacement, statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(and),
            TirData::BinOp {
                lhs: ValueId::from_tir(replacement),
                rhs: ValueId::from_tir(rhs),
            },
        )
        .finish(&pool)
        .expect_err("the branch condition must match the rewritten lhs");
    assert!(error.contains("condition"), "{error}");
}

#[test]
fn short_circuit_rhs_must_match_its_join_argument() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let lhs = b.bool_const(true, bool_ty, Span::EMPTY);
    let rhs = b.bool_const(false, bool_ty, Span::EMPTY);
    let and = b.binary(TirTag::BoolAnd, bool_ty, lhs, rhs, Span::EMPTY);
    let replacement = b.bool_const(true, bool_ty, Span::EMPTY);
    let use_replacement = b.unary(TirTag::ExprStmt, pool.void(), replacement, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), and, Span::EMPTY);
    let tir = b.finish(&[use_replacement, statement]);
    let flow = Flow::build(&tir, &pool);
    let rewritten = TirData::BinOp {
        lhs: ValueId::from_tir(lhs),
        rhs: ValueId::from_tir(replacement),
    };

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(and), rewritten)
        .finish(&pool)
        .expect_err("the logical join must receive the rewritten rhs");
    assert!(error.contains("rhs"), "{error}");

    flow.transform()
        .replace_value(ValueId::from_tir(and), rewritten)
        .replace_join_argument(1, ValueId::from_tir(replacement))
        .finish(&pool)
        .expect("updating the operation and join argument keeps them consistent");
}

#[test]
fn short_circuit_edge_value_must_match_lhs() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let lhs = b.bool_const(false, bool_ty, Span::EMPTY);
    let rhs = b.bool_const(true, bool_ty, Span::EMPTY);
    let and = b.binary(TirTag::BoolAnd, bool_ty, lhs, rhs, Span::EMPTY);
    let replacement = b.bool_const(true, bool_ty, Span::EMPTY);
    let use_replacement = b.unary(TirTag::ExprStmt, pool.void(), replacement, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), and, Span::EMPTY);
    let tir = b.finish(&[use_replacement, statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_join_argument(0, ValueId::from_tir(replacement))
        .finish(&pool)
        .expect_err("the short-circuit edge must carry the lhs value");
    assert!(error.contains("lhs"), "{error}");
}

#[test]
fn nested_diverging_match_omits_unreachable_join_arguments() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let never = pool.never();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let die = pool.intern_str("die");
    let call = b.call(
        crate::declaration::DeclId::NONE,
        die,
        &[],
        &[],
        never,
        Span::EMPTY,
    );
    let one = b.int_const(1, int, Span::EMPTY);
    let inner = b.match_expr(
        call,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Expr(one),
        }],
        Span::EMPTY,
    );
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let outer = b.match_expr(
        cond,
        int,
        &[
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(inner),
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
    let ret = b.unary(TirTag::Return, int, outer, Span::EMPTY);
    let tir = b.with_layout_context(&pool).finish(&[ret]);

    let flow = Flow::try_build(&tir, &pool).expect("dead inner arms contribute no outer value");
    let join = flow
        .joins
        .iter()
        .find(|join| join.result == ValueId::from_tir(outer))
        .expect("outer match join");
    let args = &flow.join_args[join.args.start as usize..join.args.end as usize];
    assert_eq!(args.len(), 1);
    assert_eq!(args[0].value, ValueId::from_tir(two));
}

#[test]
fn return_operation_must_match_terminator() {
    let (flow, pool, sum, _) = sum_fixture();
    let ret = flow.term_payload(flow.entry).expect("return payload");
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(ret),
            TirData::UnOp(ValueId::from_tir(sum)),
        )
        .finish(&pool)
        .expect_err("the terminator and return operation must stay synchronized");
    assert!(error.contains("terminator"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn switch_scrutinee_must_match_terminator() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let first_cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let first = b.match_expr(
        first_cond,
        void,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let second_cond = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let second = b.match_expr(
        second_cond,
        void,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let tir = b.finish(&[first, second]);
    let flow = Flow::build(&tir, &pool);
    let replacement = flow.values.inst(ValueId::from_tir(second)).data;

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("the switch must use the scrutinee in its match operation");
    assert!(error.contains("terminator"), "{error}");
}

#[test]
fn while_condition_must_match_terminator() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let first_cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let first = b.while_loop(first_cond, &[], void, Span::EMPTY);
    let second_cond = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let second = b.while_loop(second_cond, &[], void, Span::EMPTY);
    let tir = b.finish(&[first, second]);
    let flow = Flow::build(&tir, &pool);
    let replacement = flow.values.inst(ValueId::from_tir(second)).data;

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("the loop test must use the condition in its operation");
    assert!(error.contains("terminator"), "{error}");
}

#[test]
fn for_range_operands_must_match_terminator() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let first_name = pool.intern_str("first");
    let first_id = crate::tir::test_bindings::declare(&mut b, first_name, int, false);
    let first_start = b.int_const(0, int, Span::EMPTY);
    let first_end = b.int_const(1, int, Span::EMPTY);
    let first = crate::tir::test_bindings::for_range(
        &mut b,
        first_id,
        first_start,
        first_end,
        &[],
        void,
        Span::EMPTY,
    );
    let second_name = pool.intern_str("second");
    let second_id = crate::tir::test_bindings::declare(&mut b, second_name, int, false);
    let second_start = b.int_const(2, int, Span::EMPTY);
    let second_end = b.int_const(3, int, Span::EMPTY);
    let second = crate::tir::test_bindings::for_range(
        &mut b,
        second_id,
        second_start,
        second_end,
        &[],
        void,
        Span::EMPTY,
    );
    let tir = b.finish(&[first, second]);
    let flow = Flow::build(&tir, &pool);
    let replacement = flow.values.inst(ValueId::from_tir(second)).data;

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("the range test must use the operation's binding and end");
    assert!(error.contains("terminator"), "{error}");
}

#[test]
fn match_owner_token_checks_binding_identity() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, str_ty)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first_id =
        crate::tir::test_bindings::declare(&mut b, pool.intern_str("first"), str_ty, false);
    let second_id =
        crate::tir::test_bindings::declare(&mut b, pool.intern_str("second"), str_ty, false);
    let first_value = b.str_const(field, str_ty, Span::EMPTY);
    let first_aggregate = b.struct_lit(pair, &[(0, first_value)], Span::EMPTY);
    b.field_access(first_aggregate, 0, str_ty, Span::EMPTY);
    let first = b.match_expr(
        first_aggregate,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: first_id,
                ty: str_ty,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    b.field_access(first_aggregate, 0, str_ty, Span::EMPTY);
    let second = b.match_expr(
        first_aggregate,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: second_id,
                ty: str_ty,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let tir = b.finish(&[first]);
    let flow = Flow::build(&tir, &pool);
    let replacement = flow.values.inst(ValueId::from_tir(second)).data;

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("owner tokens retain their binding identity");
    assert!(error.contains("binding"), "{error}");
}

#[test]
fn zero_arm_match_is_rejected_without_panicking() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let match_ = b.match_expr(cond, pool.void(), &[], Span::EMPTY);
    let tir = b.with_layout_context(&pool).finish(&[match_]);

    let error = Flow::try_build(&tir, &pool).expect_err("a match must contain an arm");
    assert!(error.contains("arm"), "{error}");
}

#[test]
fn out_of_range_match_body_is_rejected_without_panicking() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let body = b.int_const(1, int, Span::EMPTY);
    let match_ = b.match_expr(
        cond,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Expr(body),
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
        .match_view(ValueId::from_tir(match_))
        .expect_err("match body handles must stay within the value arena");
    assert!(error.contains("Match arm"), "{error}");
}

#[test]
fn unreachable_short_circuit_join_is_accepted_without_live_arguments() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let zero = b.int_const(0, int, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, zero, Span::EMPTY);
    let lhs = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let rhs = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let and = b.binary(TirTag::BoolAnd, pool.bool_(), lhs, rhs, Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), and, Span::EMPTY);
    let tir = b.with_layout_context(&pool).finish(&[ret, statement]);

    let flow = Flow::try_build(&tir, &pool).expect("dead short-circuit code remains valid");
    let join = flow
        .joins
        .iter()
        .find(|join| join.result == ValueId::from_tir(and))
        .expect("dead logical join");
    assert!(join.args.is_empty());
    assert!(flow.blocks[join.target.0 as usize].unreachable);
}

#[test]
fn binary_operands_retain_opcode_types() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let boolean = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let boolean_stmt = b.unary(TirTag::ExprStmt, pool.void(), boolean, Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, one, two, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, sum, Span::EMPTY);
    let tir = b.finish(&[boolean_stmt, ret]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(sum),
            TirData::BinOp {
                lhs: ValueId::from_tir(boolean),
                rhs: ValueId::from_tir(two),
            },
        )
        .finish(&pool)
        .expect_err("integer arithmetic cannot acquire a bool operand");
    assert!(error.contains("type"), "{error}");
    flow.require_available(&pool).unwrap();
}

#[test]
fn elif_conditions_must_match_their_if_operation() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let first_elif = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let first = b.if_stmt(
        cond,
        &[],
        &[(first_elif, Vec::new())],
        None,
        void,
        Span::EMPTY,
    );
    let second_elif = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let second = b.if_stmt(
        cond,
        &[],
        &[(second_elif, Vec::new())],
        None,
        void,
        Span::EMPTY,
    );
    let tir = b.finish(&[first]);
    let flow = Flow::build(&tir, &pool);
    let replacement = flow.values.inst(ValueId::from_tir(second)).data;

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("every elif condition must match the IfStmt payload");
    assert!(error.contains("elif"), "{error}");
}

#[test]
fn for_range_start_must_be_available_in_the_preheader() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let id = crate::tir::test_bindings::declare(&mut b, pool.intern_str("i"), int, false);
    let first_start = b.int_const(0, int, Span::EMPTY);
    let end = b.int_const(2, int, Span::EMPTY);
    let first =
        crate::tir::test_bindings::for_range(&mut b, id, first_start, end, &[], void, Span::EMPTY);
    let second_start = b.int_const(1, int, Span::EMPTY);
    let second =
        crate::tir::test_bindings::for_range(&mut b, id, second_start, end, &[], void, Span::EMPTY);
    let tir = b.finish(&[first]);
    let flow = Flow::build(&tir, &pool);
    let replacement = flow.values.inst(ValueId::from_tir(second)).data;

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("the range start must be evaluated before the loop");
    assert!(error.contains("unavailable"), "{error}");
}

#[test]
fn for_range_end_must_be_int() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let id = crate::tir::test_bindings::declare(&mut b, pool.intern_str("i"), int, false);
    let start = b.int_const(0, int, Span::EMPTY);
    let end = b.int_const(2, int, Span::EMPTY);
    let first =
        crate::tir::test_bindings::for_range(&mut b, id, start, end, &[], void, Span::EMPTY);
    let boolean = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let boolean_stmt = b.unary(TirTag::ExprStmt, void, boolean, Span::EMPTY);
    let second =
        crate::tir::test_bindings::for_range(&mut b, id, start, boolean, &[], void, Span::EMPTY);
    let tir = b.finish(&[boolean_stmt, first]);
    let flow = Flow::build(&tir, &pool);
    let boolean_id = ValueId::from_tir(boolean);
    let mut edited = flow;
    for term in &mut edited.terms {
        if let Terminator::ForTest { end, .. } = term {
            *end = boolean_id;
        }
    }
    let replacement = edited.values.inst(ValueId::from_tir(second)).data;

    let error = edited
        .transform()
        .replace_value(ValueId::from_tir(first), replacement)
        .finish(&pool)
        .expect_err("a Boolean range end is invalid even when operands agree");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn struct_equality_requires_eq_capability() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let field = pool.intern_str("field");
    let eq_shape = pool.anon_struct(&[(field, pool.int())]);
    let non_eq_shape = pool.anon_struct(&[(field, pool.str_view())]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY).with_layout_context(&pool);
    let left_text = b.str_const(field, pool.str_(), Span::EMPTY);
    let left_view = b.to_view(left_text, pool.str_view(), Span::EMPTY);
    let left = b.struct_lit(non_eq_shape, &[(0, left_view)], Span::EMPTY);
    let left_stmt = b.unary(TirTag::ExprStmt, pool.void(), left, Span::EMPTY);
    let right_text = b.str_const(field, pool.str_(), Span::EMPTY);
    let right_view = b.to_view(right_text, pool.str_view(), Span::EMPTY);
    let right = b.struct_lit(non_eq_shape, &[(0, right_view)], Span::EMPTY);
    let right_stmt = b.unary(TirTag::ExprStmt, pool.void(), right, Span::EMPTY);
    let left_int = b.int_const(1, pool.int(), Span::EMPTY);
    let eq_left = b.struct_lit(eq_shape, &[(0, left_int)], Span::EMPTY);
    let right_int = b.int_const(2, pool.int(), Span::EMPTY);
    let eq_right = b.struct_lit(eq_shape, &[(0, right_int)], Span::EMPTY);
    let equality = b.binary(
        TirTag::StructEq,
        pool.bool_(),
        eq_left,
        eq_right,
        Span::EMPTY,
    );
    let equality_stmt = b.unary(TirTag::ExprStmt, pool.void(), equality, Span::EMPTY);
    let tir = b.finish(&[left_stmt, right_stmt, equality_stmt]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(equality),
            TirData::BinOp {
                lhs: ValueId::from_tir(left),
                rhs: ValueId::from_tir(right),
            },
        )
        .finish(&pool)
        .expect_err("struct equality requires an Eq-capable operand");
    assert!(error.contains("Eq"), "{error}");
}

#[test]
fn enum_equality_requires_eq_capability() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let eq_name = pool.intern_str("EqChoice");
    let non_eq_name = pool.intern_str("PlainChoice");
    let variant = pool.intern_str("Value");
    let eq_type = pool.declare_enum(crate::declaration::DeclId::synthetic(0), eq_name);
    pool.define_enum(
        eq_type,
        eq_name,
        &[crate::types::EnumVariantDef {
            name: variant,
            kind: crate::types::VariantKind::Unit,
            fields: Vec::new(),
        }],
        crate::types::StructFlags {
            derive_eq: true,
            ..Default::default()
        },
    );
    let non_eq_type = pool.declare_enum(crate::declaration::DeclId::synthetic(1), non_eq_name);
    pool.define_enum(
        non_eq_type,
        non_eq_name,
        &[crate::types::EnumVariantDef {
            name: variant,
            kind: crate::types::VariantKind::Unit,
            fields: Vec::new(),
        }],
        crate::types::StructFlags::default(),
    );
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY).with_layout_context(&pool);
    let left = b.enum_lit(non_eq_type, 0, false, &[], Span::EMPTY);
    let left_stmt = b.unary(TirTag::ExprStmt, pool.void(), left, Span::EMPTY);
    let right = b.enum_lit(non_eq_type, 0, false, &[], Span::EMPTY);
    let right_stmt = b.unary(TirTag::ExprStmt, pool.void(), right, Span::EMPTY);
    let eq_left = b.enum_lit(eq_type, 0, false, &[], Span::EMPTY);
    let eq_right = b.enum_lit(eq_type, 0, false, &[], Span::EMPTY);
    let equality = b.binary(TirTag::EnumEq, pool.bool_(), eq_left, eq_right, Span::EMPTY);
    let equality_stmt = b.unary(TirTag::ExprStmt, pool.void(), equality, Span::EMPTY);
    let tir = b.finish(&[left_stmt, right_stmt, equality_stmt]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(equality),
            TirData::BinOp {
                lhs: ValueId::from_tir(left),
                rhs: ValueId::from_tir(right),
            },
        )
        .finish(&pool)
        .expect_err("enum equality requires an Eq-capable operand");
    assert!(error.contains("Eq"), "{error}");
}

#[test]
fn copy_match_binding_identity_is_checked_without_a_place() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let binding = crate::tir::test_bindings::declare(&mut b, field, int, false);
    let other =
        crate::tir::test_bindings::declare(&mut b, pool.intern_str("other"), pool.str_(), false);
    let payload = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, payload)], Span::EMPTY);
    let value = b.var(binding, int, Span::EMPTY);
    let match_ = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: binding,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let ret = b.unary(TirTag::Return, int, match_, Span::EMPTY);
    let tir = b.finish(&[ret]);
    let flow = Flow::build(&tir, &pool);
    assert!(flow.resolve(binding).is_none());

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(value),
            TirData::Var(crate::tir::BindingId::from_index(99)),
        )
        .finish(&pool)
        .expect_err("an unknown binding is invalid even without read storage");
    assert!(error.contains("binding"), "{error}");

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(value), TirData::Var(other))
        .finish(&pool)
        .expect_err("a copy binding retains its declared type");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn copy_match_binding_cannot_be_rebound_across_arms() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first = crate::tir::test_bindings::declare(&mut b, pool.intern_str("first"), int, false);
    let second = crate::tir::test_bindings::declare(&mut b, pool.intern_str("second"), int, false);
    let first_payload = b.int_const(1, int, Span::EMPTY);
    let first_aggregate = b.struct_lit(pair, &[(0, first_payload)], Span::EMPTY);
    let first_value = b.var(first, int, Span::EMPTY);
    let first_match = b.match_expr(
        first_aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: first,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(first_value),
        }],
        Span::EMPTY,
    );
    let first_stmt = b.unary(TirTag::ExprStmt, pool.void(), first_match, Span::EMPTY);
    let second_value = b.var(second, int, Span::EMPTY);
    let second_match = b.match_expr(
        first_aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: second,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(second_value),
        }],
        Span::EMPTY,
    );
    let tir = b.finish(&[first_stmt]);
    let flow = Flow::build(&tir, &pool);
    assert!(flow.resolve(first).is_none() && flow.resolve(second).is_none());

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first_value), TirData::Var(second))
        .finish(&pool)
        .expect_err("rebinding requires rebuilt definition availability");
    assert!(error.contains("binding availability"), "{error}");

    let error = flow
        .transform()
        .replace_value(ValueId::from_tir(first_value), TirData::Int(0))
        .replace_value(ValueId::from_tir(first_value), TirData::Var(second))
        .finish(&pool)
        .expect_err("an intermediate payload cannot bypass binding preservation");
    assert!(error.contains("binding availability"), "{error}");

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(first_match),
            flow.values.inst(ValueId::from_tir(second_match)).data,
        )
        .finish(&pool)
        .expect_err("match rewrites must preserve Copy binding definitions");
    assert!(error.contains("binding availability"), "{error}");
}

#[test]
fn debug_repr_rejects_non_renderable_operand() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let value = b.int_const(1, int, Span::EMPTY);
    let debug = b.push_typed(
        TirTag::DebugRepr,
        TirData::UnOp(value),
        pool.str_(),
        Span::EMPTY,
    );
    let debug_stmt = b.unary(TirTag::ExprStmt, pool.void(), debug, Span::EMPTY);
    let text = pool.intern_str("text");
    let text = b.str_const(text, pool.str_(), Span::EMPTY);
    let text_stmt = b.unary(TirTag::ExprStmt, pool.void(), text, Span::EMPTY);
    let tir = b.finish(&[text_stmt, debug_stmt]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(debug),
            TirData::UnOp(ValueId::from_tir(text)),
        )
        .finish(&pool)
        .expect_err("strings are not DebugRepr operands");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn unary_operands_retain_opcode_types() {
    for tag in [TirTag::INeg, TirTag::FNeg, TirTag::BoolNot] {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
        let valid = match tag {
            TirTag::INeg => b.int_const(1, pool.int(), Span::EMPTY),
            TirTag::FNeg => b.float_const(1.0, pool.float(), Span::EMPTY),
            TirTag::BoolNot => b.bool_const(true, pool.bool_(), Span::EMPTY),
            _ => unreachable!(),
        };
        let result_ty = b.ty_of(valid);
        let operation = b.unary(tag, result_ty, valid, Span::EMPTY);
        let operation_stmt = b.unary(TirTag::ExprStmt, pool.void(), operation, Span::EMPTY);
        let invalid = match tag {
            TirTag::BoolNot => b.int_const(1, pool.int(), Span::EMPTY),
            _ => b.bool_const(true, pool.bool_(), Span::EMPTY),
        };
        let invalid_stmt = b.unary(TirTag::ExprStmt, pool.void(), invalid, Span::EMPTY);
        let tir = b.finish(&[invalid_stmt, operation_stmt]);
        let flow = Flow::build(&tir, &pool);

        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(operation),
                TirData::UnOp(ValueId::from_tir(invalid)),
            )
            .finish(&pool)
            .expect_err("unary operand types must match their opcode");
        assert!(error.contains("type"), "{tag:?}: {error}");
    }
}

#[test]
fn unary_conversion_operands_retain_opcode_types() {
    for tag in [TirTag::StrLen, TirTag::ErrorUnionCoerce] {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let int = pool.int();
        let result_ty = match tag {
            TirTag::StrLen => int,
            TirTag::ErrorUnionCoerce => {
                let name = pool.intern_str("Problem");
                let member = pool.declare_error(crate::declaration::DeclId::synthetic(0), name);
                pool.define_error(
                    member,
                    crate::types::EnumVariantDef {
                        name,
                        kind: crate::types::VariantKind::Unit,
                        fields: Vec::new(),
                    },
                );
                pool.error_union(member, int)
            }
            _ => unreachable!(),
        };
        let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
        let valid = match tag {
            TirTag::StrLen => {
                let text = pool.intern_str("text");
                b.str_const(text, pool.str_(), Span::EMPTY)
            }
            TirTag::ErrorUnionCoerce => b.int_const(1, int, Span::EMPTY),
            _ => unreachable!(),
        };
        let operation = b.push_typed(tag, TirData::UnOp(valid), result_ty, Span::EMPTY);
        let operation_stmt = b.unary(TirTag::ExprStmt, pool.void(), operation, Span::EMPTY);
        let invalid = match tag {
            TirTag::StrLen => b.int_const(1, int, Span::EMPTY),
            TirTag::ErrorUnionCoerce => b.bool_const(true, pool.bool_(), Span::EMPTY),
            _ => unreachable!(),
        };
        let invalid_stmt = b.unary(TirTag::ExprStmt, pool.void(), invalid, Span::EMPTY);
        let tir = b.finish(&[invalid_stmt, operation_stmt]);
        let flow = Flow::build(&tir, &pool);

        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(operation),
                TirData::UnOp(ValueId::from_tir(invalid)),
            )
            .finish(&pool)
            .expect_err("conversion operand types must match their opcode");
        assert!(error.contains("type"), "{tag:?}: {error}");
    }
}

#[test]
fn struct_payload_types_are_checked() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let field = pool.intern_str("field");
    let int_shape = pool.anon_struct(&[(field, pool.int())]);
    let bool_shape = pool.anon_struct(&[(field, pool.bool_())]);
    let (flow, target, other, error_encoded) = {
        let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
        let target_value = b.int_const(1, pool.int(), Span::EMPTY);
        let target = b.struct_lit(int_shape, &[(0, target_value)], Span::EMPTY);
        let target_stmt = b.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
        let other_value = b.bool_const(true, pool.bool_(), Span::EMPTY);
        let other = b.struct_lit(bool_shape, &[(0, other_value)], Span::EMPTY);
        let other_stmt = b.unary(TirTag::ExprStmt, pool.void(), other, Span::EMPTY);
        let error_encoded = b.struct_lit(pool.error_type(), &[(0, target_value)], Span::EMPTY);
        let tir = b.finish(&[other_stmt, target_stmt]);
        (Flow::build(&tir, &pool), target, other, error_encoded)
    };
    for replacement in [other, error_encoded] {
        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(target),
                flow.values.inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect_err("the encoded struct type must match the operation type");
        assert!(error.contains("encoded type"), "{error}");
        assert!(
            error.contains(&format!("{:?}", ValueId::from_tir(target))),
            "{error}"
        );
    }

    let (flow, target, invalid) = {
        let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
        let invalid_value = b.bool_const(false, pool.bool_(), Span::EMPTY);
        let invalid_stmt = b.unary(TirTag::ExprStmt, pool.void(), invalid_value, Span::EMPTY);
        let target_value = b.int_const(1, pool.int(), Span::EMPTY);
        let target = b.struct_lit(int_shape, &[(0, target_value)], Span::EMPTY);
        let target_stmt = b.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
        let invalid = b.struct_lit(int_shape, &[(0, invalid_value)], Span::EMPTY);
        let mut tir = b.finish(&[invalid_stmt, target_stmt]);
        tir.instructions[invalid.index()].ty = pool.error_type();
        (Flow::build(&tir, &pool), target, invalid)
    };
    flow.require_available(&pool)
        .expect("the baseline must be valid before the replacement");
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(invalid)).data,
        )
        .finish(&pool)
        .expect_err("struct field values must match their declared types");
    assert!(error.contains("field 0"), "{error}");
    assert!(
        error.contains(&format!("{:?}", ValueId::from_tir(target))),
        "{error}"
    );
}

#[test]
fn enum_payload_types_are_checked() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let variant = pool.intern_str("Value");
    let field = pool.intern_str("0");
    let int_name = pool.intern_str("IntChoice");
    let int_type = pool.declare_enum(crate::declaration::DeclId::synthetic(0), int_name);
    pool.define_enum(
        int_type,
        int_name,
        &[crate::types::EnumVariantDef {
            name: variant,
            kind: crate::types::VariantKind::Tuple,
            fields: vec![(field, pool.int())],
        }],
        crate::types::StructFlags::default(),
    );
    let bool_name = pool.intern_str("BoolChoice");
    let bool_type = pool.declare_enum(crate::declaration::DeclId::synthetic(1), bool_name);
    pool.define_enum(
        bool_type,
        bool_name,
        &[crate::types::EnumVariantDef {
            name: variant,
            kind: crate::types::VariantKind::Tuple,
            fields: vec![(field, pool.bool_())],
        }],
        crate::types::StructFlags::default(),
    );
    let (flow, target, other, error_encoded) = {
        let mut b =
            TirBuilder::new(main, vec![], pool.void(), Span::EMPTY).with_layout_context(&pool);
        let target_value = b.int_const(1, pool.int(), Span::EMPTY);
        let target = b.enum_lit(int_type, 0, true, &[(0, target_value)], Span::EMPTY);
        let target_stmt = b.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
        let other_value = b.bool_const(true, pool.bool_(), Span::EMPTY);
        let other = b.enum_lit(bool_type, 0, true, &[(0, other_value)], Span::EMPTY);
        let other_stmt = b.unary(TirTag::ExprStmt, pool.void(), other, Span::EMPTY);
        let error_encoded = b.enum_lit(pool.error_type(), 0, false, &[], Span::EMPTY);
        let tir = b.finish(&[other_stmt, target_stmt]);
        (Flow::build(&tir, &pool), target, other, error_encoded)
    };
    for replacement in [other, error_encoded] {
        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(target),
                flow.values.inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect_err("the encoded enum type must match the operation type");
        assert!(error.contains("encoded type"), "{error}");
        assert!(
            error.contains(&format!("{:?}", ValueId::from_tir(target))),
            "{error}"
        );
    }

    let (flow, target, invalid) = {
        let mut b =
            TirBuilder::new(main, vec![], pool.void(), Span::EMPTY).with_layout_context(&pool);
        let invalid_value = b.bool_const(false, pool.bool_(), Span::EMPTY);
        let invalid_stmt = b.unary(TirTag::ExprStmt, pool.void(), invalid_value, Span::EMPTY);
        let target_value = b.int_const(1, pool.int(), Span::EMPTY);
        let target = b.enum_lit(int_type, 0, true, &[(0, target_value)], Span::EMPTY);
        let target_stmt = b.unary(TirTag::ExprStmt, pool.void(), target, Span::EMPTY);
        let invalid = b.enum_lit(int_type, 0, true, &[(0, invalid_value)], Span::EMPTY);
        let mut tir = b.finish(&[invalid_stmt, target_stmt]);
        tir.instructions[invalid.index()].ty = pool.error_type();
        (Flow::build(&tir, &pool), target, invalid)
    };
    flow.require_available(&pool)
        .expect("the baseline must be valid before the replacement");
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values.inst(ValueId::from_tir(invalid)).data,
        )
        .finish(&pool)
        .expect_err("enum payload values must match their declared types");
    assert!(error.contains("field 0"), "{error}");
    assert!(
        error.contains(&format!("{:?}", ValueId::from_tir(target))),
        "{error}"
    );
}

#[test]
fn inferred_union_enum_literal_is_rejected_without_panicking() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let inferred = pool.inferred_error_union(pool.int());
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let literal = b.enum_lit(inferred, 0, false, &[], Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), literal, Span::EMPTY);
    let tir = b.with_layout_context(&pool).finish(&[statement]);

    let error = Flow::try_build(&tir, &pool).expect_err("inferred unions are not literal layouts");
    assert!(error.contains("type"), "{error}");
}
