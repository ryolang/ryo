use super::*;
use crate::tir::{TirBuilder, TirData, TirTag};
use crate::types::InternPool;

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
