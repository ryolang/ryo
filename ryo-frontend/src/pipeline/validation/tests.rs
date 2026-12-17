use super::*;
use crate::pipeline::BuiltProgram;
use ryo_core::compilation::CompilationContext;
use ryo_core::declaration::DeclId;
use ryo_core::source::SourceId;
use ryo_core::tir::{
    BindingId, Discriminant, TirBuilder, TirData, TirParam, TirRef, TirTag, TypedMatchArm,
    TypedMatchBody, match_extra,
};
use ryo_core::types::StringId;

fn builder(pool: &mut InternPool) -> TirBuilder {
    let name = pool.intern_str("main");
    TirBuilder::new(name, vec![], pool.void(), ryo_core::span::Span::EMPTY)
        .with_decl(DeclId::synthetic(0))
        .with_layout_context(pool)
}

fn reject(tir: Tir, pool: &InternPool, expected: &str) {
    let error = BuiltProgram::build(vec![tir], pool)
        .analysis_ready(pool)
        .err()
        .expect("malformed TIR must stop analysis");
    assert!(error.contains(expected), "{error}");
}

#[test]
fn rejects_out_of_range_struct_field_projection() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut builder = builder(&mut pool);
    let value = builder.int_const(1, pool.int(), span);
    let object = builder.struct_lit(struct_ty, &[(0, value)], span);
    let access = builder.push_typed(
        TirTag::FieldAccess,
        TirData::FieldAccess {
            object,
            field_index: 0,
        },
        pool.int(),
        span,
    );
    let end = builder.unary(TirTag::Return, pool.void(), access, span);
    let tir = builder.finish(&[end]);
    let mut out_of_range = tir.clone();
    out_of_range.instructions[access.index()].data = TirData::FieldAccess {
        object,
        field_index: 1,
    };
    let mut wrong_type = tir;
    wrong_type.instructions[access.index()].ty = pool.bool_();

    reject(out_of_range, &pool, "field index");
    reject(wrong_type, &pool, "projection type");
}

#[test]
fn rejects_loop_instructions_as_value_operands() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = builder(&mut pool);
    let cond = builder.bool_const(true, pool.bool_(), span);
    let body = builder.push_typed(TirTag::Break, TirData::None, pool.void(), span);
    let loop_ = builder.while_loop(cond, &[body], pool.void(), span);
    let end = builder.unary(TirTag::Return, pool.void(), loop_, span);
    let tir = builder.finish(&[end]);

    reject(tir, &pool, "statement-only instruction");
}

#[test]
fn accepts_if_statement_as_assert_operand() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = builder(&mut pool);
    let cond = builder.bool_const(true, pool.bool_(), span);
    let if_ = builder.if_stmt(cond, &[], &[], None, pool.void(), span);
    let statement = builder.unary(TirTag::ExprStmt, pool.void(), if_, span);
    let tir = builder.finish(&[statement]);

    assert!(
        BuiltProgram::build(vec![tir], &pool)
            .analysis_ready(&pool)
            .is_ok()
    );
}

#[test]
fn accepts_if_statement_as_void_error_union_success() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let error_name = pool.intern_str("Failure");
    let failure = pool.declare_error(DeclId::synthetic(40), error_name);
    pool.define_error(
        failure,
        ryo_core::types::EnumVariantDef {
            name: error_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let target = pool.error_union(failure, pool.void());
    let name = pool.intern_str("main");
    let mut builder = TirBuilder::new(name, vec![], target, span)
        .with_decl(DeclId::synthetic(0))
        .with_layout_context(&pool);
    let cond = builder.bool_const(true, pool.bool_(), span);
    let assertion = builder.if_stmt(cond, &[], &[], None, pool.void(), span);
    let success = builder.error_union_coerce(assertion, target, span);
    let end = builder.unary(TirTag::Return, target, success, span);
    let tir = builder.finish(&[end]);

    assert!(
        BuiltProgram::build(vec![tir], &pool)
            .analysis_ready(&pool)
            .is_ok()
    );
}

#[test]
fn accepts_if_statement_in_void_match_arm() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let mut match_builder = builder(&mut pool);
    let scrutinee = match_builder.bool_const(true, pool.bool_(), span);
    let condition = match_builder.bool_const(true, pool.bool_(), span);
    let assertion = match_builder.if_stmt(condition, &[], &[], None, pool.void(), span);
    let matched = match_builder.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Expr(assertion),
        }],
        span,
    );
    let statement = match_builder.unary(TirTag::ExprStmt, pool.void(), matched, span);
    let match_tir = match_builder.finish(&[statement]);
    assert!(
        BuiltProgram::build(vec![match_tir], &pool)
            .analysis_ready(&pool)
            .is_ok()
    );
}

#[test]
fn rejects_if_statement_as_match_scrutinee() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = builder(&mut pool);
    let condition = builder.bool_const(true, pool.bool_(), span);
    let assertion = builder.if_stmt(condition, &[], &[], None, pool.void(), span);
    let body = builder.return_void(pool.void(), span);
    let matched = builder.match_expr(
        assertion,
        pool.void(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Stmts(&[body]),
        }],
        span,
    );
    let statement = builder.unary(TirTag::ExprStmt, pool.void(), matched, span);
    let tir = builder.finish(&[statement]);

    reject(tir, &pool, "statement-only instruction");
}

#[test]
fn rejects_if_statement_as_value_operand() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = builder(&mut pool);
    let cond = builder.bool_const(true, pool.bool_(), span);
    let if_ = builder.if_stmt(cond, &[], &[], None, pool.void(), span);
    let value = builder.int_const(1, pool.int(), span);
    let sum = builder.binary(TirTag::IAdd, pool.int(), if_, value, span);
    let statement = builder.unary(TirTag::ExprStmt, pool.void(), sum, span);
    let tir = builder.finish(&[statement]);

    reject(tir, &pool, "statement-only instruction");
}

#[test]
fn rejects_shared_instruction_references() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let mut duplicate_root_builder = builder(&mut pool);
    let value = duplicate_root_builder.int_const(1, pool.int(), span);
    let statement = duplicate_root_builder.unary(TirTag::ExprStmt, pool.void(), value, span);
    let mut duplicate_root = duplicate_root_builder.finish(&[statement]);
    duplicate_root.extra.push(statement.raw());
    duplicate_root.body.len = 2;

    let mut shared_operand_builder = builder(&mut pool);
    let first = shared_operand_builder.int_const(1, pool.int(), span);
    let first_statement = shared_operand_builder.unary(TirTag::ExprStmt, pool.void(), first, span);
    let second = shared_operand_builder.int_const(2, pool.int(), span);
    let second_statement =
        shared_operand_builder.unary(TirTag::ExprStmt, pool.void(), second, span);
    let mut shared_operand = shared_operand_builder.finish(&[first_statement, second_statement]);
    shared_operand.instructions[second_statement.index()].data = TirData::UnOp(first);

    for tir in [duplicate_root, shared_operand] {
        reject(tir, &pool, "more than one parent");
    }
}

#[test]
fn accepts_distinct_reads_of_one_binding() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let name = pool.intern_str("main");
    let param = pool.intern_str("value");
    let mut builder = TirBuilder::new(
        name,
        vec![TirParam::new(
            BindingId::from_index(0),
            param,
            pool.int(),
            ryo_core::tir::ParamMode::Borrow,
            span,
        )],
        pool.void(),
        span,
    )
    .with_decl(DeclId::synthetic(0))
    .with_layout_context(&pool);
    let first = builder.var(BindingId::from_index(0), pool.int(), span);
    let first_statement = builder.unary(TirTag::ExprStmt, pool.void(), first, span);
    let second = builder.var(BindingId::from_index(0), pool.int(), span);
    let second_statement = builder.unary(TirTag::ExprStmt, pool.void(), second, span);
    let tir = builder.finish(&[first_statement, second_statement]);

    assert!(
        BuiltProgram::build(vec![tir], &pool)
            .analysis_ready(&pool)
            .is_ok()
    );
}

#[test]
fn validates_runtime_call_arity() {
    let cases = [
        ("print", 0),
        ("process_exit", 0),
        ("io_eprint", 0),
        ("process_argc", 1),
        ("process_argv", 0),
        ("process_env", 0),
        ("io_read_line", 1),
        ("int_to_str", 0),
        ("float_to_str", 0),
        ("bool_to_str", 0),
        ("str_push", 0),
        ("bytes_push", 0),
        ("__ryo_panic", 1),
        ("__ryo_str_from_view", 0),
        ("__ryo_bytes_repr", 0),
        ("__ryo_bytes_from_view", 0),
        ("__ryo_bytes_to_str", 0),
        ("__ryo_str_to_bytes", 0),
    ];
    for (name, supplied) in cases {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let name = pool.intern_str(name);
        let mut builder = builder(&mut pool);
        let args = (0..supplied)
            .map(|_| builder.int_const(1, pool.int(), span))
            .collect::<Vec<_>>();
        let modes = vec![ryo_core::tir::ParamMode::Borrow; supplied];
        let call = builder.builtin_call(name, &args, &modes, pool.void(), span);
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, span);
        let tir = builder.finish(&[statement]);
        reject(tir, &pool, "runtime call arity mismatch");
    }

    for name in ["process_argc", "io_read_line"] {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let name = pool.intern_str(name);
        let mut builder = builder(&mut pool);
        let result = if pool.str(name) == "process_argc" {
            pool.int()
        } else {
            pool.str_()
        };
        let call = builder.builtin_call(name, &[], &[], result, span);
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, span);
        let tir = builder.finish(&[statement]);
        assert!(
            BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .is_ok(),
            "zero-argument runtime callee must remain valid"
        );
    }
}

#[test]
fn rejects_invalid_text_and_byte_string_handles() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;

    let mut named = builder(&mut pool).finish(&[]);
    named.name = StringId::from_raw(u32::MAX);

    let text = pool.intern_str("fixture");
    let mut string_builder = builder(&mut pool);
    let string = string_builder.str_const(text, pool.str_(), span);
    let statement = string_builder.unary(TirTag::ExprStmt, pool.void(), string, span);
    let mut string_tir = string_builder.finish(&[statement]);
    string_tir.instructions[string.index()].data = TirData::Str(StringId::from_raw(u32::MAX));

    let mut bytes_builder = builder(&mut pool);
    let bytes = bytes_builder.bytes_const(text, pool.bytes(), span);
    let statement = bytes_builder.unary(TirTag::ExprStmt, pool.void(), bytes, span);
    let mut bytes_tir = bytes_builder.finish(&[statement]);
    bytes_tir.instructions[bytes.index()].data = TirData::Str(StringId::from_raw(u32::MAX));

    for tir in [named, string_tir, bytes_tir] {
        reject(tir, &pool, "string handle");
    }
}

#[test]
fn rejects_invalid_string_handles_in_match_patterns() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let text = pool.intern_str("fixture");

    let mut discriminant_builder = builder(&mut pool);
    let scrutinee = discriminant_builder.str_const(text, pool.str_(), span);
    let body = discriminant_builder.int_const(1, pool.int(), span);
    let matched = discriminant_builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Str(text),
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    let mut discriminant_tir = discriminant_builder.finish(&[matched]);
    discriminant_tir.extra[match_extra::ARMS_START + match_extra::DISC_PAYLOAD] = u32::MAX;

    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.str_())]);
    let mut guard_builder = builder(&mut pool);
    let field_value = guard_builder.str_const(text, pool.str_(), span);
    let scrutinee = guard_builder.struct_lit(struct_ty, &[(0, field_value)], span);
    let body = guard_builder.int_const(1, pool.int(), span);
    let matched = guard_builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[(0, ryo_core::ast::LitPattern::Str(text))],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    let mut guard_tir = guard_builder.finish(&[matched]);
    let TirData::Extra(range) = guard_tir.instructions[matched.index()].data else {
        unreachable!()
    };
    let guard_payload = range.offset as usize + match_extra::ARMS_START + 10;
    assert_eq!(guard_tir.extra[guard_payload], text.raw());
    guard_tir.extra[guard_payload] = u32::MAX;

    for tir in [discriminant_tir, guard_tir] {
        reject(tir, &pool, "string handle");
    }
}

#[test]
fn rejects_mismatched_instruction_and_span_counts() {
    let mut pool = InternPool::new();
    let tir = builder(&mut pool).finish(&[]);
    assert!(
        BuiltProgram::build(vec![tir.clone()], &pool)
            .analysis_ready(&pool)
            .is_ok()
    );
    let mut missing_span = tir.clone();
    missing_span.spans.pop();
    let mut extra_span = tir;
    extra_span.spans.push(ryo_core::span::Span::EMPTY);

    reject(missing_span, &pool, "span count");
    reject(extra_span, &pool, "span count");
}

#[test]
fn rejects_destructure_field_type_mismatch() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut builder = builder(&mut pool);
    let value = builder.int_const(1, pool.int(), span);
    let rhs = builder.struct_lit(struct_ty, &[(0, value)], span);
    let plan = builder.destructure(rhs, &[(0, None, pool.int())], span);
    let mut tir = builder.finish(&[plan]);
    let TirData::Extra(range) = tir.instructions[plan.index()].data else {
        unreachable!()
    };
    tir.extra[range.offset as usize + 4] = pool.bool_().raw();

    reject(tir, &pool, "destructure field type mismatch");
}

#[test]
fn rejects_out_of_range_destructure_fields() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut builder = builder(&mut pool);
    let value = builder.int_const(1, pool.int(), span);
    let rhs = builder.struct_lit(struct_ty, &[(0, value)], span);
    let plan = builder.destructure(rhs, &[(0, None, pool.int())], span);
    let mut tir = builder.finish(&[plan]);
    let TirData::Extra(range) = tir.instructions[plan.index()].data else {
        unreachable!()
    };
    tir.extra[range.offset as usize + 2] = 1;

    reject(tir, &pool, "destructure field index");
}

#[test]
fn rejects_incomplete_and_duplicate_literal_fields() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut empty_builder = builder(&mut pool);
    let empty = empty_builder.struct_lit(struct_ty, &[], span);
    let end = empty_builder.unary(TirTag::Return, pool.void(), empty, span);
    let empty_struct = empty_builder.finish(&[end]);

    let other = pool.intern_str("other");
    let pair_ty = pool.anon_struct(&[(field, pool.int()), (other, pool.int())]);
    let mut duplicate_builder = builder(&mut pool);
    let first = duplicate_builder.int_const(1, pool.int(), span);
    let second = duplicate_builder.int_const(2, pool.int(), span);
    let duplicate = duplicate_builder.struct_lit(pair_ty, &[(0, first), (1, second)], span);
    let end = duplicate_builder.unary(TirTag::Return, pool.void(), duplicate, span);
    let mut duplicate_struct = duplicate_builder.finish(&[end]);
    duplicate_struct.extra[4] = 0;

    let enum_name = pool.intern_str("Choice");
    let enum_ty = pool.declare_enum(DeclId::synthetic(40), enum_name);
    let variant_name = pool.intern_str("A");
    pool.define_enum(
        enum_ty,
        enum_name,
        &[ryo_core::types::EnumVariantDef {
            name: variant_name,
            kind: ryo_core::types::VariantKind::Tuple,
            fields: vec![(field, pool.int())],
        }],
        ryo_core::types::StructFlags::default(),
    );
    let mut enum_builder = builder(&mut pool);
    let empty = enum_builder.enum_lit(enum_ty, 0, false, &[], span);
    let end = enum_builder.unary(TirTag::Return, pool.void(), empty, span);
    let empty_enum = enum_builder.finish(&[end]);

    reject(empty_struct, &pool, "exactly once");
    reject(duplicate_struct, &pool, "malformed literal payload");
    reject(empty_enum, &pool, "exactly once");
}

fn match_with_guard(pool: &mut InternPool, literal: ryo_core::ast::LitPattern) -> (Tir, TirRef) {
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.str_())]);
    let text = pool.intern_str("fixture");
    let mut builder = builder(pool);
    let value = builder.str_const(text, pool.str_(), span);
    let scrutinee = builder.struct_lit(struct_ty, &[(0, value)], span);
    let body = builder.int_const(1, pool.int(), span);
    let matched = builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[(0, literal)],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    (builder.finish(&[matched]), matched)
}

#[test]
fn rejects_match_guards_that_disagree_with_the_field_layout() {
    let mut pool = InternPool::new();
    let text = pool.intern_str("fixture");
    let (mut out_of_range, matched) =
        match_with_guard(&mut pool, ryo_core::ast::LitPattern::Str(text));
    let TirData::Extra(range) = out_of_range.instructions[matched.index()].data else {
        unreachable!()
    };
    out_of_range.extra[range.offset as usize + match_extra::ARMS_START + 8] = 1;

    let (wrong_type, _) = match_with_guard(&mut pool, ryo_core::ast::LitPattern::Bool(true));

    reject(out_of_range, &pool, "guard field index");
    reject(wrong_type, &pool, "guard type");
}

#[test]
fn rejects_match_bindings_without_payload_layout() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let enum_name = pool.intern_str("Choice");
    let enum_ty = pool.declare_enum(DeclId::synthetic(40), enum_name);
    let variant_name = pool.intern_str("A");
    pool.define_enum(
        enum_ty,
        enum_name,
        &[ryo_core::types::EnumVariantDef {
            name: variant_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        }],
        ryo_core::types::StructFlags::default(),
    );
    let mut builder = builder(&mut pool);
    let binding = builder.register_binding(ryo_core::tir::BindingInfo::new(
        pool.intern_str("bound"),
        pool.int(),
        ryo_core::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ryo_core::tir::ScopeId::from_index(0),
        span,
    ));
    let scrutinee = builder.enum_lit(enum_ty, 0, false, &[], span);
    let body = builder.var(binding, pool.int(), span);
    let matched = builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[ryo_core::tir::MatchBinding {
                field_index: 0,
                id: binding,
                ty: pool.int(),
            }],
            guards: &[],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    let statement = builder.unary(TirTag::ExprStmt, pool.void(), matched, span);
    let tir = builder.finish(&[statement]);
    reject(tir, &pool, "no payload layout");

    let mut valid_builder = self::builder(&mut pool);
    let scrutinee = valid_builder.enum_lit(enum_ty, 0, false, &[], span);
    let body = valid_builder.int_const(0, pool.int(), span);
    let matched = valid_builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    let statement = valid_builder.unary(TirTag::ExprStmt, pool.void(), matched, span);
    let valid = valid_builder.finish(&[statement]);
    assert!(
        BuiltProgram::build(vec![valid], &pool)
            .analysis_ready(&pool)
            .is_ok()
    );
}

#[test]
fn rejects_incomplete_consuming_destructure_plan() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let id = pool.intern_str("id");
    let text = pool.intern_str("text");
    let struct_ty = pool.anon_struct(&[(id, pool.int()), (text, pool.str_())]);
    let mut builder = builder(&mut pool);
    let id = builder.int_const(1, pool.int(), span);
    let text = builder.str_const(pool.intern_str("fixture"), pool.str_(), span);
    let rhs = builder.struct_lit(struct_ty, &[(0, id), (1, text)], span);
    let plan = builder.destructure(rhs, &[(0, None, pool.int())], span);
    let tir = builder.finish(&[plan]);

    reject(tir, &pool, "exactly once");
}

#[test]
fn rejects_literal_field_operand_type_mismatches() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut struct_builder = builder(&mut pool);
    let value = struct_builder.bool_const(true, pool.bool_(), span);
    let literal = struct_builder.struct_lit(struct_ty, &[(0, value)], span);
    let end = struct_builder.unary(TirTag::Return, pool.void(), literal, span);
    let struct_tir = struct_builder.finish(&[end]);

    let enum_name = pool.intern_str("Choice");
    let enum_ty = pool.declare_enum(DeclId::synthetic(40), enum_name);
    let variant_name = pool.intern_str("A");
    pool.define_enum(
        enum_ty,
        enum_name,
        &[ryo_core::types::EnumVariantDef {
            name: variant_name,
            kind: ryo_core::types::VariantKind::Tuple,
            fields: vec![(field, pool.int())],
        }],
        ryo_core::types::StructFlags::default(),
    );
    let mut enum_builder = builder(&mut pool);
    let value = enum_builder.bool_const(true, pool.bool_(), span);
    let literal = enum_builder.enum_lit(enum_ty, 0, false, &[(0, value)], span);
    let end = enum_builder.unary(TirTag::Return, pool.void(), literal, span);
    let enum_tir = enum_builder.finish(&[end]);

    for tir in [struct_tir, enum_tir] {
        reject(tir, &pool, "literal field type");
    }
}

#[test]
fn rejects_out_of_range_match_variant() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let enum_name = pool.intern_str("Choice");
    let enum_ty = pool.declare_enum(DeclId::synthetic(40), enum_name);
    let variant_name = pool.intern_str("A");
    let field = pool.intern_str("value");
    pool.define_enum(
        enum_ty,
        enum_name,
        &[ryo_core::types::EnumVariantDef {
            name: variant_name,
            kind: ryo_core::types::VariantKind::Tuple,
            fields: vec![(field, pool.int())],
        }],
        ryo_core::types::StructFlags::default(),
    );
    let mut builder = builder(&mut pool);
    let binding_name = pool.intern_str("bound");
    let binding = builder.register_binding(ryo_core::tir::BindingInfo::new(
        binding_name,
        pool.int(),
        ryo_core::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ryo_core::tir::ScopeId::from_index(0),
        span,
    ));
    let value = builder.int_const(1, pool.int(), span);
    let scrutinee = builder.enum_lit(enum_ty, 0, false, &[(0, value)], span);
    let body = builder.var(binding, pool.int(), span);
    let matched = builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Variant(0),
            bindings: &[ryo_core::tir::MatchBinding {
                field_index: 0,
                id: binding,
                ty: pool.int(),
            }],
            guards: &[],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    let tir = builder.finish(&[matched]);
    let TirData::Extra(range) = tir.instructions[matched.index()].data else {
        unreachable!()
    };
    let mut wrong_variant = tir.clone();
    wrong_variant.extra
        [range.offset as usize + match_extra::ARMS_START + match_extra::DISC_PAYLOAD] = 1;
    let mut wrong_field = tir.clone();
    wrong_field.extra[range.offset as usize + match_extra::ARMS_START + 8] = 1;
    let mut wrong_type = tir;
    wrong_type.extra[range.offset as usize + match_extra::ARMS_START + 10] = pool.bool_().raw();

    reject(wrong_variant, &pool, "match variant index");
    reject(wrong_field, &pool, "match binding field index");
    reject(wrong_type, &pool, "match binding type mismatch");
}

#[test]
fn rejects_out_of_range_anonymous_struct_match_binding() {
    let mut pool = InternPool::new();
    let span = ryo_core::span::Span::EMPTY;
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut builder = builder(&mut pool);
    let binding_name = pool.intern_str("bound");
    let binding = builder.register_binding(ryo_core::tir::BindingInfo::new(
        binding_name,
        pool.int(),
        ryo_core::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ryo_core::tir::ScopeId::from_index(0),
        span,
    ));
    let value = builder.int_const(1, pool.int(), span);
    let scrutinee = builder.struct_lit(struct_ty, &[(0, value)], span);
    let body = builder.var(binding, pool.int(), span);
    let matched = builder.match_expr(
        scrutinee,
        pool.int(),
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[ryo_core::tir::MatchBinding {
                field_index: 0,
                id: binding,
                ty: pool.int(),
            }],
            guards: &[],
            body: TypedMatchBody::Expr(body),
        }],
        span,
    );
    let mut tir = builder.finish(&[matched]);
    let TirData::Extra(range) = tir.instructions[matched.index()].data else {
        unreachable!()
    };
    tir.extra[range.offset as usize + match_extra::ARMS_START + 7] = 1;

    reject(tir, &pool, "match binding field index");
}

fn register_sourced_main(context: &mut CompilationContext, source: SourceId) -> DeclId {
    let span = ryo_core::span::Span::in_source(source, 0, 4);
    let uir = {
        let pool = context.pool_mut();
        let name = pool.intern_str("main");
        let mut uir = ryo_core::uir::Uir::new().with_layout_context(pool);
        uir.func_bodies.push(ryo_core::uir::FuncBody {
            name,
            params: vec![],
            return_type: None,
            body: ryo_core::extra::ExtraRange { offset: 0, len: 0 },
            span,
        });
        uir
    };
    context.register_declarations(&uir).unwrap().functions[0]
}

fn sourced_cleanup(context: &CompilationContext, decl: DeclId) -> crate::pipeline::CleanupProgram {
    let pool = context.pool();
    let span = context.declarations().function(decl).unwrap().span;
    let name = pool.find_str("main").unwrap();
    let mut builder = TirBuilder::new(name, vec![], pool.void(), span)
        .with_decl(decl)
        .with_layout_context(pool);
    let end = builder.return_void(pool.void(), span);
    let tir = builder.finish(&[end]);
    BuiltProgram::build(vec![tir], pool)
        .analyze(pool, &mut ryo_core::diag::DiagSink::new())
        .expect("synthetic source-backed artifact should analyze")
}

#[test]
fn backend_transition_uses_the_context_pool_for_current_rebuilt_artifacts() {
    let mut context = CompilationContext::new();
    let old_source = context.register_source("main.ryo".into(), "first".into());
    let old_decl = register_sourced_main(&mut context, old_source);
    let old_cleanup = sourced_cleanup(&context, old_decl);
    let new_source = context.replace_source(old_source, "second".into()).unwrap();
    let new_decl = register_sourced_main(&mut context, new_source);
    let new_cleanup = sourced_cleanup(&context, new_decl);

    let error = old_cleanup
        .require_backend_transition(&context)
        .expect_err("the old source revision must not publish");
    assert!(error.contains("stale declaration"), "{error}");
    let _ready = new_cleanup
        .require_backend_transition(&context)
        .expect("the rebuilt artifact must publish through the context pool");
}

#[test]
fn backend_transition_rejects_artifacts_from_a_foreign_pool() {
    let mut source_context = CompilationContext::new();
    let source = source_context.register_source("main.ryo".into(), "first".into());
    let decl = register_sourced_main(&mut source_context, source);
    let cleanup = sourced_cleanup(&source_context, decl);
    let foreign_context = CompilationContext::new();

    let error = cleanup
        .require_backend_transition(&foreign_context)
        .expect_err("foreign artifacts must not publish");
    assert!(
        error.contains("different type and layout context"),
        "{error}"
    );
}

#[test]
fn backend_rejects_duplicate_declaration_ids() {
    let mut context = CompilationContext::new();
    let source = context.register_source("main.ryo".into(), "source".into());
    let decl = register_sourced_main(&mut context, source);
    let mut analyzed = sourced_cleanup(&context, decl);
    let duplicate_tir = analyzed.built.tirs[0].clone();
    let duplicate_flow = analyzed.built.flows[0].clone();
    analyzed.built.tirs.push(duplicate_tir);
    analyzed.built.flows.push(duplicate_flow);

    let error = analyzed
        .require_backend_transition(&context)
        .expect_err("one declaration identity cannot have two backend bodies");
    assert!(error.contains("duplicate backend declaration"), "{error}");
}

#[test]
fn backend_rejects_missing_cleanup_artifact() {
    let mut context = CompilationContext::new();
    let source = context.register_source("main.ryo".into(), "source".into());
    let decl = register_sourced_main(&mut context, source);
    let mut analyzed = sourced_cleanup(&context, decl);
    analyzed.cleanup = ryo_core::ownership::OwnershipSidecar::default();

    let error = analyzed
        .require_backend_transition(&context)
        .expect_err("every declaration requires its cleanup artifact");
    assert!(error.contains("missing cleanup artifact"), "{error}");
}

#[test]
fn backend_rejects_extra_cleanup_artifact() {
    let mut context = CompilationContext::new();
    let source = context.register_source("main.ryo".into(), "source".into());
    let decl = register_sourced_main(&mut context, source);
    let mut analyzed = sourced_cleanup(&context, decl);
    let extra_name = context.pool_mut().intern_str("extra");
    analyzed
        .cleanup
        .insert(
            DeclId::synthetic(0),
            ryo_core::ownership::FunctionSidecar::new(extra_name, 1),
        )
        .expect("extra cleanup insertion");

    let error = analyzed
        .require_backend_transition(&context)
        .expect_err("an unmatched cleanup artifact must not be hidden in the batch");
    assert!(error.contains("cleanup artifact per body"), "{error}");
}

#[test]
fn backend_rejects_typed_body_without_matching_flow() {
    let mut context = CompilationContext::new();
    let source = context.register_source("main.ryo".into(), "source".into());
    let decl = register_sourced_main(&mut context, source);
    let mut analyzed = sourced_cleanup(&context, decl);
    analyzed.built.flows.pop();

    let error = analyzed
        .require_backend_transition(&context)
        .expect_err("a typed body without Flow must not skip validation");
    assert!(error.contains("cleanup artifact per body"), "{error}");
}
