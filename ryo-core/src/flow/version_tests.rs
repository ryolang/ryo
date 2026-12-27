use super::{Flow, PlaceId};
use crate::ast::CompoundOp;
use crate::tir::{
    BindingInfo, BindingKind, Discriminant, ScopeId, Span, Tir, TirBuilder, TirTag, TypedMatchArm,
    TypedMatchBody,
};
use crate::types::InternPool;

fn copy_match_and_local(include_local: bool) -> (Tir, InternPool) {
    let mut pool = InternPool::new();
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair_ty = pool.anon_struct(&[(field, int)]);
    let main = pool.intern_str("main");
    let copy_name = pool.intern_str("copy");
    let root_name = pool.intern_str("root");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let copy_id = builder.register_binding(BindingInfo::new(
        copy_name,
        int,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let root = include_local.then(|| {
        let root_id = builder.register_binding(BindingInfo::new(
            root_name,
            int,
            BindingKind::Local {
                mutable: false,
                borrowed: false,
            },
            ScopeId::from_index(0),
            Span::EMPTY,
        ));
        let one = builder.int_const(1, int, Span::EMPTY);
        builder.var_decl(root_id, false, int, one, Span::EMPTY)
    });
    let value = builder.int_const(2, int, Span::EMPTY);
    let scrutinee = builder.struct_lit(pair_ty, &[(0, value)], Span::EMPTY);
    let match_ = builder.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: copy_id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let statements = match root {
        Some(root) => vec![root, match_],
        None => vec![match_],
    };
    (builder.finish(&statements), pool)
}

#[test]
fn flow_lookup_stamp_rejects_cross_length_alias() {
    let (tir, pool) = copy_match_and_local(false);
    let flow = Flow::build(&tir, &pool);
    let mut malformed = flow.clone();
    malformed.binding_places = vec![Some(PlaceId(u32::MAX)), Some(PlaceId(u32::MAX))];

    malformed
        .require_body(&tir)
        .expect_err("cross-length lookup alias must fail require_body without restamping");
    malformed.content_stamp = malformed.representation_stamp();
    malformed
        .require_bindings(&tir, &pool)
        .expect_err("dense validation must reject the mismatched lookup length after restamping");
}

#[test]
fn flow_lookup_stamp_rejects_equal_length_alias() {
    let (tir, pool) = copy_match_and_local(true);
    let flow = Flow::build(&tir, &pool);
    let mut original = flow.clone();
    original.binding_places = vec![None, Some(PlaceId(u32::MAX))];
    original.content_stamp = original.representation_stamp();
    let mut alias = original.clone();
    alias.binding_places.reverse();

    alias
        .require_body(&tir)
        .expect_err("equal-length lookup alias must fail require_body without restamping");
    alias.content_stamp = alias.representation_stamp();
    alias
        .require_bindings(&tir, &pool)
        .expect_err("dense validation must reject the out-of-bounds place after restamping");
}

#[test]
fn flow_require_bindings_rejects_foreign_pool_without_tokens() {
    let (tir, pool) = copy_match_and_local(false);
    let flow = Flow::build(&tir, &pool);
    assert!(
        flow.places
            .iter()
            .all(|place| !matches!(place, super::Place::Token { .. })),
        "fixture must not contain move tokens"
    );
    let foreign = InternPool::new();
    let error = flow
        .require_bindings(&tir, &foreign)
        .expect_err("a foreign pool must fail before body and binding validation");
    assert!(
        error.contains("different type and layout context"),
        "{error}"
    );
}

enum CopyArmUse {
    Read,
    Assign,
    CompoundAssign,
}

fn copy_match_with_arm(arm_use: CopyArmUse) -> (Tir, InternPool) {
    let mut pool = InternPool::new();
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair_ty = pool.anon_struct(&[(field, int)]);
    let main = pool.intern_str("main");
    let copy_name = pool.intern_str("copy");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let copy_id = builder.register_binding(BindingInfo::new(
        copy_name,
        int,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let value = builder.int_const(1, int, Span::EMPTY);
    let scrutinee = builder.struct_lit(pair_ty, &[(0, value)], Span::EMPTY);
    let arm_statement = match arm_use {
        CopyArmUse::Read => {
            let read = builder.var(copy_id, int, Span::EMPTY);
            builder.unary(TirTag::ExprStmt, pool.void(), read, Span::EMPTY)
        }
        CopyArmUse::Assign => {
            let value = builder.int_const(2, int, Span::EMPTY);
            builder.assign(copy_id, int, value, Span::EMPTY)
        }
        CopyArmUse::CompoundAssign => {
            let value = builder.int_const(2, int, Span::EMPTY);
            builder.compound_assign(copy_id, CompoundOp::Add, int, value, Span::EMPTY)
        }
    };
    let match_ = builder.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: copy_id,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[arm_statement]),
        }],
        Span::EMPTY,
    );
    (builder.with_layout_context(&pool).finish(&[match_]), pool)
}

#[test]
fn flow_try_build_allows_read_of_placeless_copy_binding() {
    let (tir, pool) = copy_match_with_arm(CopyArmUse::Read);
    Flow::try_build(&tir, &pool).expect("an active place-less Copy read is valid");
}

#[test]
fn flow_try_build_rejects_assign_to_placeless_copy_binding() {
    let (tir, pool) = copy_match_with_arm(CopyArmUse::Assign);
    let error = Flow::try_build(&tir, &pool)
        .expect_err("assignment to a place-less Copy binding must not drop its write");
    assert!(error.contains("no Flow place for write"), "{error}");
}

#[test]
fn flow_try_build_rejects_compound_assign_to_placeless_copy_binding() {
    let (tir, pool) = copy_match_with_arm(CopyArmUse::CompoundAssign);
    let error = Flow::try_build(&tir, &pool)
        .expect_err("compound assignment to a place-less Copy binding must not drop its write");
    assert!(error.contains("no Flow place for write"), "{error}");
}

fn match_with_wrong_field_token() -> (Tir, InternPool) {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let pair_ty = pool.anon_struct(&[(first, str_ty), (second, str_ty)]);
    let main = pool.intern_str("main");
    let binding_name = pool.intern_str("payload");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let binding_id = builder.register_binding(BindingInfo::new(
        binding_name,
        str_ty,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let first_value = builder.str_const(first, str_ty, Span::EMPTY);
    let second_value = builder.str_const(second, str_ty, Span::EMPTY);
    let scrutinee =
        builder.struct_lit(pair_ty, &[(0, first_value), (1, second_value)], Span::EMPTY);
    builder.field_access(scrutinee, 0, str_ty, Span::EMPTY);
    let match_ = builder.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 1,
                id: binding_id,
                ty: str_ty,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    (builder.with_layout_context(&pool).finish(&[match_]), pool)
}

#[test]
fn flow_try_build_rejects_match_token_with_wrong_field_index() {
    let (tir, pool) = match_with_wrong_field_token();
    let error = Flow::try_build(&tir, &pool)
        .expect_err("owner token field index must match its binding's canonical field");
    assert!(error.contains("field index"), "{error}");
}

#[derive(Clone, Copy)]
enum TokenFailure {
    MatchMissing,
    MatchWrongType,
    MatchTagDataMismatch,
    MatchWrongReceiver,
    DestructureMissing,
    DestructureWrongType,
    DestructureTagDataMismatch,
    DestructureWrongReceiver,
}

fn malformed_token_case(failure: TokenFailure) -> (Tir, InternPool) {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair_ty = pool.anon_struct(&[(field, str_ty)]);
    let main = pool.intern_str("main");
    let binding_name = pool.intern_str("payload");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let binding_id = builder.register_binding(BindingInfo::new(
        binding_name,
        str_ty,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let value = builder.str_const(field, str_ty, Span::EMPTY);
    let scrutinee = builder.struct_lit(pair_ty, &[(0, value)], Span::EMPTY);
    let token = match failure {
        TokenFailure::MatchWrongType | TokenFailure::DestructureWrongType => {
            Some(builder.field_access(scrutinee, 0, int, Span::EMPTY))
        }
        TokenFailure::MatchTagDataMismatch | TokenFailure::DestructureTagDataMismatch => {
            Some(builder.field_access(scrutinee, 0, str_ty, Span::EMPTY))
        }
        TokenFailure::MatchWrongReceiver | TokenFailure::DestructureWrongReceiver => {
            let other = builder.struct_lit(pair_ty, &[(0, value)], Span::EMPTY);
            Some(builder.field_access(other, 0, str_ty, Span::EMPTY))
        }
        _ => None,
    };
    let instruction = match failure {
        TokenFailure::MatchMissing
        | TokenFailure::MatchWrongType
        | TokenFailure::MatchTagDataMismatch
        | TokenFailure::MatchWrongReceiver => builder.match_expr(
            scrutinee,
            pool.void(),
            &[TypedMatchArm {
                span: Span::EMPTY,
                discriminant: Discriminant::Wildcard,
                bindings: &[crate::tir::MatchBinding {
                    field_index: 0,
                    id: binding_id,
                    ty: str_ty,
                }],
                guards: &[],
                body: TypedMatchBody::Stmts(&[]),
            }],
            Span::EMPTY,
        ),
        TokenFailure::DestructureMissing
        | TokenFailure::DestructureWrongType
        | TokenFailure::DestructureTagDataMismatch
        | TokenFailure::DestructureWrongReceiver => {
            builder.destructure(scrutinee, &[(0, Some(binding_id), str_ty)], Span::EMPTY)
        }
    };
    let mut tir = builder.with_layout_context(&pool).finish(&[instruction]);
    if matches!(
        failure,
        TokenFailure::MatchTagDataMismatch | TokenFailure::DestructureTagDataMismatch
    ) {
        let token = token.expect("tag/data mismatch fixture has a token");
        tir.instructions[token.index()].data = crate::tir::TirData::None;
    }
    (tir, pool)
}

#[test]
fn flow_try_build_rejects_missing_match_token_without_panic() {
    let (tir, pool) = malformed_token_case(TokenFailure::MatchMissing);
    let error = Flow::try_build(&tir, &pool).expect_err("missing match token must be an error");
    assert!(error.contains("field access"), "{error}");
}

#[test]
fn flow_try_build_rejects_wrongly_typed_match_token_without_panic() {
    let (tir, pool) = malformed_token_case(TokenFailure::MatchWrongType);
    let error = Flow::try_build(&tir, &pool).expect_err("wrong token type must be an error");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn flow_try_build_rejects_missing_destructure_token_without_panic() {
    let (tir, pool) = malformed_token_case(TokenFailure::DestructureMissing);
    let error =
        Flow::try_build(&tir, &pool).expect_err("missing destructure token must be an error");
    assert!(error.contains("field access"), "{error}");
}

#[test]
fn flow_try_build_rejects_wrongly_typed_destructure_token_without_panic() {
    let (tir, pool) = malformed_token_case(TokenFailure::DestructureWrongType);
    let error = Flow::try_build(&tir, &pool).expect_err("wrong token type must be an error");
    assert!(error.contains("type"), "{error}");
}

#[test]
fn flow_try_build_rejects_match_token_tag_data_mismatch_without_panic() {
    let (tir, pool) = malformed_token_case(TokenFailure::MatchTagDataMismatch);
    let error = Flow::try_build(&tir, &pool)
        .expect_err("a FieldAccess tag with inconsistent data must be an ordinary error");
    assert!(error.contains("field access"), "{error}");
}

#[test]
fn flow_try_build_rejects_destructure_token_tag_data_mismatch_without_panic() {
    let (tir, pool) = malformed_token_case(TokenFailure::DestructureTagDataMismatch);
    let error = Flow::try_build(&tir, &pool)
        .expect_err("a FieldAccess tag with inconsistent data must be an ordinary error");
    assert!(error.contains("field access"), "{error}");
}

#[test]
fn flow_try_build_accepts_non_copy_parameter_scrutinee_tokens() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let field = pool.intern_str("field");
    let pair_ty = pool.anon_struct(&[(field, str_ty)]);
    let main = pool.intern_str("main");
    let param_name = pool.intern_str("input");
    let binding_name = pool.intern_str("payload");
    let param_id = crate::tir::BindingId::from_index(0);
    let param = crate::tir::TirParam::new(
        param_id,
        param_name,
        pair_ty,
        crate::tir::ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let binding_id = builder.register_binding(BindingInfo::new(
        binding_name,
        str_ty,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let scrutinee = builder.var(param_id, pair_ty, Span::EMPTY);
    let token = builder.field_access(scrutinee, 0, str_ty, Span::EMPTY);
    let match_ = builder.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: binding_id,
                ty: str_ty,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let tir = builder.with_layout_context(&pool).finish(&[match_]);
    let tokens = tir
        .match_owner_tokens(match_, &pool)
        .expect("a non-Copy parameter-scrutinee token is valid");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].owner, token);
    Flow::try_build(&tir, &pool).expect("parameter-scrutinee match must build Flow");
}

#[test]
fn flow_try_build_rejects_match_token_with_wrong_receiver() {
    let (tir, pool) = malformed_token_case(TokenFailure::MatchWrongReceiver);
    let error =
        Flow::try_build(&tir, &pool).expect_err("a match token must project the match scrutinee");
    assert!(error.contains("different aggregate"), "{error}");
}

#[test]
fn flow_try_build_rejects_destructure_token_with_wrong_receiver() {
    let (tir, pool) = malformed_token_case(TokenFailure::DestructureWrongReceiver);
    let error = Flow::try_build(&tir, &pool)
        .expect_err("a destructure token must project the destructure RHS");
    assert!(error.contains("different aggregate"), "{error}");
}

#[derive(Clone, Copy)]
enum RequiredMutationCall {
    Inout,
    InoutNever,
    Push,
}

#[derive(Clone, Copy)]
enum RequiredMutationReceiver {
    Copy,
    FirstLocal,
}

struct RequiredMutationFixture {
    tir: Tir,
    pool: InternPool,
    call: crate::tir::TirRef,
    argument: crate::tir::TirRef,
    copy_binding: crate::tir::BindingId,
    first_local: crate::tir::BindingId,
    second_local: crate::tir::BindingId,
}

fn required_mutation_fixture(
    call_kind: RequiredMutationCall,
    receiver: RequiredMutationReceiver,
) -> RequiredMutationFixture {
    let mut pool = InternPool::new();
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair_ty = pool.anon_struct(&[(field, int)]);
    let main = pool.intern_str("main");
    let copy_name = pool.intern_str("copy");
    let first_name = pool.intern_str("first");
    let second_name = pool.intern_str("second");
    let call_name = pool.intern_str(match call_kind {
        RequiredMutationCall::Inout | RequiredMutationCall::InoutNever => "mutate",
        RequiredMutationCall::Push => "str_push",
    });
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let local = |builder: &mut TirBuilder, name| {
        builder.register_binding(BindingInfo::new(
            name,
            int,
            BindingKind::Local {
                mutable: true,
                borrowed: false,
            },
            ScopeId::from_index(1),
            Span::EMPTY,
        ))
    };
    let copy_binding = local(&mut builder, copy_name);
    let first_local = local(&mut builder, first_name);
    let second_local = local(&mut builder, second_name);
    let value = builder.int_const(1, int, Span::EMPTY);
    let scrutinee = builder.struct_lit(pair_ty, &[(0, value)], Span::EMPTY);
    let first_value = builder.int_const(2, int, Span::EMPTY);
    let first_decl = builder.var_decl(first_local, true, int, first_value, Span::EMPTY);
    let second_value = builder.int_const(3, int, Span::EMPTY);
    let second_decl = builder.var_decl(second_local, true, int, second_value, Span::EMPTY);
    let argument_binding = match receiver {
        RequiredMutationReceiver::Copy => copy_binding,
        RequiredMutationReceiver::FirstLocal => first_local,
    };
    let argument = builder.var(argument_binding, int, Span::EMPTY);
    let mode = match call_kind {
        RequiredMutationCall::Inout | RequiredMutationCall::InoutNever => {
            crate::tir::ParamMode::Inout
        }
        RequiredMutationCall::Push => crate::tir::ParamMode::Borrow,
    };
    let return_type = match call_kind {
        RequiredMutationCall::InoutNever => pool.never(),
        _ => pool.void(),
    };
    let call = builder.call(
        crate::declaration::DeclId::NONE,
        call_name,
        &[argument],
        &[mode],
        return_type,
        Span::EMPTY,
    );
    let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, Span::EMPTY);
    let match_ = builder.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: copy_binding,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[first_decl, second_decl, statement]),
        }],
        Span::EMPTY,
    );
    let tir = builder.with_layout_context(&pool).finish(&[match_]);
    RequiredMutationFixture {
        tir,
        pool,
        call,
        argument,
        copy_binding,
        first_local,
        second_local,
    }
}

fn missing_copy_mutation_artifact(
    call_kind: RequiredMutationCall,
) -> (Tir, InternPool, Flow, crate::tir::TirRef) {
    let fixture = required_mutation_fixture(call_kind, RequiredMutationReceiver::FirstLocal);
    let RequiredMutationFixture {
        tir,
        pool,
        call,
        argument,
        copy_binding,
        ..
    } = fixture;
    let mut flow = Flow::build(&tir, &pool);
    flow.values.instructions[argument.index()].data = crate::tir::TirData::Var(copy_binding);
    let step = flow.step_index_of(call).expect("call step") as usize;
    flow.steps[step].facts.mutations = None;
    flow.content_stamp = flow.representation_stamp();
    flow.source_execution_stamp = flow.content_stamp;
    assert_eq!(flow.mutations(&flow.steps[step].facts).count(), 0);
    (tir, pool, flow, call)
}

#[test]
fn flow_try_build_rejects_inout_to_placeless_copy_binding() {
    let fixture =
        required_mutation_fixture(RequiredMutationCall::Inout, RequiredMutationReceiver::Copy);
    let error = Flow::try_build(&fixture.tir, &fixture.pool)
        .expect_err("an inout argument requires actual storage");
    assert!(error.contains("no Flow place for mutation"), "{error}");
}

#[test]
fn flow_try_build_rejects_push_to_placeless_copy_binding() {
    let fixture =
        required_mutation_fixture(RequiredMutationCall::Push, RequiredMutationReceiver::Copy);
    let error = Flow::try_build(&fixture.tir, &fixture.pool)
        .expect_err("a push receiver requires actual storage");
    assert!(error.contains("no Flow place for mutation"), "{error}");
}

#[test]
fn flow_require_bindings_rejects_missing_inout_mutation_for_placeless_copy() {
    let (tir, pool, flow, _) = missing_copy_mutation_artifact(RequiredMutationCall::Inout);
    let error = flow
        .require_bindings(&tir, &pool)
        .expect_err("a published Flow must not omit required inout mutation storage");
    assert!(error.contains("mutation"), "{error}");
}

#[test]
fn flow_require_bindings_rejects_missing_push_mutation_for_placeless_copy() {
    let (tir, pool, flow, _) = missing_copy_mutation_artifact(RequiredMutationCall::Push);
    let error = flow
        .require_bindings(&tir, &pool)
        .expect_err("a published Flow must not omit required push mutation storage");
    assert!(error.contains("mutation"), "{error}");
}

#[test]
fn flow_require_bindings_rejects_wrong_inout_mutation_storage() {
    let fixture = required_mutation_fixture(
        RequiredMutationCall::Inout,
        RequiredMutationReceiver::FirstLocal,
    );
    let RequiredMutationFixture {
        tir,
        pool,
        argument,
        second_local,
        ..
    } = fixture;
    let mut flow = Flow::build(&tir, &pool);
    flow.values.instructions[argument.index()].data = crate::tir::TirData::Var(second_local);
    flow.content_stamp = flow.representation_stamp();
    flow.source_execution_stamp = flow.content_stamp;
    let error = flow
        .require_bindings(&tir, &pool)
        .expect_err("a nonempty mutation list must name the argument's actual storage");
    assert!(error.contains("mutation"), "{error}");
}

#[test]
fn flow_inout_records_the_argument_place() {
    let fixture = required_mutation_fixture(
        RequiredMutationCall::Inout,
        RequiredMutationReceiver::FirstLocal,
    );
    let flow = Flow::try_build(&fixture.tir, &fixture.pool).expect("valid inout call");
    let expected = flow.resolve(fixture.first_local).expect("local place");
    let facts = flow.facts_of(fixture.call).expect("call facts");
    assert_eq!(flow.mutations(facts).collect::<Vec<_>>(), vec![expected]);
    flow.require_bindings(&fixture.tir, &fixture.pool)
        .expect("valid inout mutation storage must publish");
}

#[test]
fn flow_try_build_rejects_never_inout_to_placeless_copy_binding() {
    let fixture = required_mutation_fixture(
        RequiredMutationCall::InoutNever,
        RequiredMutationReceiver::Copy,
    );
    let error = Flow::try_build(&fixture.tir, &fixture.pool)
        .expect_err("a diverging inout argument still requires actual storage");
    assert!(error.contains("no Flow place for mutation"), "{error}");
}

#[test]
fn flow_require_bindings_rejects_never_inout_to_placeless_copy() {
    let fixture = required_mutation_fixture(
        RequiredMutationCall::InoutNever,
        RequiredMutationReceiver::FirstLocal,
    );
    let RequiredMutationFixture {
        tir,
        pool,
        call,
        argument,
        copy_binding,
        ..
    } = fixture;
    let mut flow = Flow::build(&tir, &pool);
    flow.values.instructions[argument.index()].data = crate::tir::TirData::Var(copy_binding);
    flow.content_stamp = flow.representation_stamp();
    flow.source_execution_stamp = flow.content_stamp;
    assert!(flow.terms.iter().any(|term| matches!(
        term,
        super::Terminator::Call { call: term_call, .. } if *term_call == call
    )));
    let error = flow
        .require_bindings(&tir, &pool)
        .expect_err("diverging calls must validate required mutation storage");
    assert!(error.contains("mutation"), "{error}");
}

#[test]
fn flow_inout_never_with_storage_builds_and_publishes() {
    let fixture = required_mutation_fixture(
        RequiredMutationCall::InoutNever,
        RequiredMutationReceiver::FirstLocal,
    );
    let flow = Flow::try_build(&fixture.tir, &fixture.pool).expect("valid diverging inout call");
    flow.require_bindings(&fixture.tir, &fixture.pool)
        .expect("valid diverging inout storage must publish");
}
