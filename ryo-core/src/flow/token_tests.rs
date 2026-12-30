use super::*;
use crate::tir::{Discriminant, TirBuilder, TirData, TirTag, TypedMatchArm, TypedMatchBody};
use crate::types::InternPool;

fn same_typed_token_replacement(
    destructure: bool,
) -> (
    Flow,
    InternPool,
    TirRef,
    [TirRef; 2],
    crate::extra::ExtraRange,
    TirRef,
    crate::extra::ExtraRange,
) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let pair = pool.anon_struct(&[(first, str_ty), (second, str_ty)]);
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first_binding = b.register_binding(crate::tir::BindingInfo::new(
        first,
        str_ty,
        crate::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        crate::tir::ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let second_binding = b.register_binding(crate::tir::BindingInfo::new(
        second,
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
    let other_first = b.str_const(pool.intern_str("other_first"), str_ty, Span::EMPTY);
    let other_second = b.str_const(pool.intern_str("other_second"), str_ty, Span::EMPTY);
    let other = b.struct_lit(pair, &[(0, other_first), (1, other_second)], Span::EMPTY);
    let first_token = b.field_access(aggregate, 0, str_ty, Span::EMPTY);
    let second_token = b.field_access(aggregate, 1, str_ty, Span::EMPTY);
    let owner = if destructure {
        b.destructure(
            aggregate,
            &[
                (0, Some(first_binding), str_ty),
                (1, Some(second_binding), str_ty),
            ],
            Span::EMPTY,
        )
    } else {
        b.match_expr(
            aggregate,
            pool.void(),
            &[TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Wildcard,
                bindings: &[
                    crate::tir::MatchBinding {
                        field_index: 0,
                        id: first_binding,
                        ty: str_ty,
                    },
                    crate::tir::MatchBinding {
                        field_index: 1,
                        id: second_binding,
                        ty: str_ty,
                    },
                ],
                guards: &[],
                body: TypedMatchBody::Stmts(&[]),
            }],
            Span::EMPTY,
        )
    };
    let other_stmt = b.unary(TirTag::ExprStmt, pool.void(), other, Span::EMPTY);
    let mut tir = b.finish(&[other_stmt, owner]);
    let owner_range = match tir.inst(owner).data {
        TirData::Extra(range) => range,
        _ => panic!("token owner must carry an extra payload"),
    };
    let replacement_range = crate::extra::ExtraRange {
        offset: tir.extra.len() as u32,
        len: owner_range.len,
    };
    let replacement_words = tir.extra[owner_range.as_range()].to_vec();
    tir.extra.extend_from_slice(&replacement_words);
    tir.extra[replacement_range.offset as usize] = other.raw();
    let invalid_type_range = crate::extra::ExtraRange {
        offset: tir.extra.len() as u32,
        len: 8,
    };
    tir.extra.extend_from_slice(&[
        aggregate.raw(),
        2,
        0,
        first_binding.raw() + 1,
        str_ty.raw(),
        1,
        second_binding.raw() + 1,
        pool.int().raw(),
    ]);
    (
        Flow::build(&tir, &pool),
        pool,
        owner,
        [first_token, second_token],
        replacement_range,
        aggregate,
        invalid_type_range,
    )
}

#[test]
fn same_typed_aggregate_replacement_rejects_stale_match_tokens() {
    let (flow, pool, owner, _tokens, replacement, _aggregate, _invalid) =
        same_typed_token_replacement(false);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(owner),
            TirData::Extra(replacement).map_refs(ValueId::from_tir),
        )
        .finish(&pool)
        .expect_err("stale match tokens must not follow a replacement aggregate");
    assert_eq!(
        error,
        "Flow terminator scrutinee or arm count does not match its Match"
    );
}

#[test]
fn same_typed_aggregate_replacement_rejects_stale_destructure_tokens() {
    let (flow, pool, owner, _tokens, replacement, _aggregate, _invalid) =
        same_typed_token_replacement(true);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(owner),
            TirData::Extra(replacement).map_refs(ValueId::from_tir),
        )
        .finish(&pool)
        .expect_err("stale destructure tokens must not follow a replacement aggregate");
    assert!(
        error.contains("receiver") || error.contains("field"),
        "{error}"
    );
}

#[test]
fn owner_token_order_is_checked() {
    let (flow, pool, _owner, tokens, _replacement, aggregate, _invalid) =
        same_typed_token_replacement(true);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(tokens[0]),
            TirData::FieldAccess {
                object: ValueId::from_tir(aggregate),
                field_index: 1,
            },
        )
        .replace_value(
            ValueId::from_tir(tokens[1]),
            TirData::FieldAccess {
                object: ValueId::from_tir(aggregate),
                field_index: 0,
            },
        )
        .finish(&pool)
        .expect_err("swapped token order must not validate against plan order");
    assert!(
        error.contains("receiver") || error.contains("field"),
        "{error}"
    );
}

#[test]
fn destructure_owner_token_type_is_checked() {
    let (flow, pool, owner, _tokens, _replacement, _aggregate, invalid_type_range) =
        same_typed_token_replacement(true);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(owner),
            TirData::Extra(invalid_type_range).map_refs(ValueId::from_tir),
        )
        .finish(&pool)
        .expect_err("an incompatible token type must be rejected");
    assert!(error.contains("type"), "{error}");
}
