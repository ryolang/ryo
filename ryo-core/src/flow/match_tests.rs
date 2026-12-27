use super::*;
use crate::tir::{Discriminant, TirBuilder, TirTag, TypedMatchArm, TypedMatchBody};
use crate::types::InternPool;

fn binding(
    b: &mut TirBuilder,
    name: crate::types::StringId,
    ty: crate::types::TypeId,
) -> BindingId {
    crate::tir::test_bindings::declare(b, name, ty, false)
}

#[test]
fn match_rewrites_preserve_binding_arms() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let id = binding(&mut b, pool.intern_str("x"), int);
    let payload = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, payload)], Span::EMPTY);
    let value = b.var(id, int, Span::EMPTY);
    let other = b.int_const(2, int, Span::EMPTY);
    let bound_arm = TypedMatchArm {
        span: Span::EMPTY,
        discriminant: Discriminant::Bool(true),
        bindings: &[crate::tir::MatchBinding {
            field_index: 0,
            id,
            ty: int,
        }],
        guards: &[],
        body: TypedMatchBody::Expr(value),
    };
    let empty_arm = TypedMatchArm {
        span: Span::EMPTY,
        discriminant: Discriminant::Bool(false),
        bindings: &[],
        guards: &[],
        body: TypedMatchBody::Expr(other),
    };
    let first = b.match_expr(aggregate, int, &[bound_arm, empty_arm], Span::EMPTY);
    let second = b.match_expr(aggregate, int, &[empty_arm, bound_arm], Span::EMPTY);
    let statement = b.unary(TirTag::ExprStmt, pool.void(), first, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(first),
            flow.values.inst(ValueId::from_tir(second)).data,
        )
        .finish(&pool)
        .expect_err("a binding cannot move to another arm without rebuilding its steps");
    assert!(error.contains("binding availability"), "{error}");
}

#[test]
fn match_rewrites_preserve_binding_metadata() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let first_name = pool.intern_str("first");
    let second_name = pool.intern_str("second");
    let pair = pool.anon_struct(&[(first_name, int), (second_name, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let id = binding(&mut b, pool.intern_str("x"), int);
    let first_payload = b.int_const(1, int, Span::EMPTY);
    let second_payload = b.int_const(2, int, Span::EMPTY);
    let aggregate = b.struct_lit(
        pair,
        &[(0, first_payload), (1, second_payload)],
        Span::EMPTY,
    );
    let value = b.var(id, int, Span::EMPTY);
    let first = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let second = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 1,
                id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let statement = b.unary(TirTag::ExprStmt, pool.void(), first, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(first),
            flow.values.inst(ValueId::from_tir(second)).data,
        )
        .finish(&pool)
        .expect_err("binding field metadata cannot change without rebuilding arm steps");
    assert!(error.contains("binding availability"), "{error}");
}

#[test]
fn copy_match_binding_type_is_checked_against_layout() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, pool.str_())]);
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let id = binding(&mut b, pool.intern_str("x"), int);
    let text = pool.intern_str("text");
    let text_value = b.str_const(text, pool.str_(), Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, text_value)], Span::EMPTY);
    let value = b.var(id, int, Span::EMPTY);
    let match_ = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let ret = b.unary(TirTag::Return, int, match_, Span::EMPTY);
    let tir = b.with_layout_context(&pool).finish(&[ret]);

    let error =
        Flow::try_build(&tir, &pool).expect_err("copy bindings must match their field type");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn switch_arm_count_must_match_match_payload() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let payload = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, payload)], Span::EMPTY);
    let first_body = b.int_const(1, int, Span::EMPTY);
    let second_body = b.int_const(2, int, Span::EMPTY);
    let first = b.match_expr(
        aggregate,
        int,
        &[
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(first_body),
            },
            TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: TypedMatchBody::Expr(second_body),
            },
        ],
        Span::EMPTY,
    );
    let second = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Expr(first_body),
        }],
        Span::EMPTY,
    );
    let statement = b.unary(TirTag::ExprStmt, pool.void(), first, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);
    let mut edited = flow;
    edited.values.instructions[first.index()].data =
        edited.values.inst(ValueId::from_tir(second)).data;

    let error = edited
        .transform()
        .finish(&pool)
        .expect_err("switch destinations must match the match arm count");
    assert!(error.contains("arm count"), "{error}");
}

#[test]
fn variant_discriminant_on_struct_is_rejected_without_panicking() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let id = binding(&mut b, pool.intern_str("x"), int);
    let payload = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, payload)], Span::EMPTY);
    let value = b.var(id, int, Span::EMPTY);
    let first = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let second = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Variant(0),
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let statement = b.unary(TirTag::ExprStmt, pool.void(), first, Span::EMPTY);
    let tir = b.finish(&[statement]);
    let flow = Flow::build(&tir, &pool);

    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(first),
            flow.values.inst(ValueId::from_tir(second)).data,
        )
        .finish(&pool)
        .expect_err("a variant discriminant requires an enum scrutinee");
    assert!(error.contains("scrutinee"), "{error}");
}

#[test]
fn copy_match_binding_type_matches_registration() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, pool.bool_())]);
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let id = binding(&mut b, pool.intern_str("x"), int);
    let payload = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, payload)], Span::EMPTY);
    let value = b.var(id, int, Span::EMPTY);
    let match_ = b.match_expr(
        aggregate,
        int,
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id,
                ty: pool.bool_(),
            }],
            guards: &[],
            body: TypedMatchBody::Expr(value),
        }],
        Span::EMPTY,
    );
    let ret = b.unary(TirTag::Return, int, match_, Span::EMPTY);
    let tir = b.with_layout_context(&pool).finish(&[ret]);

    let error = Flow::try_build(&tir, &pool)
        .expect_err("a binding's match type must equal its registered type");
    assert!(error.contains("registration"), "{error}");
}
