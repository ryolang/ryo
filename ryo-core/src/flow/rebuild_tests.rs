use super::*;
use crate::extra::ExtraRange;
use crate::tir::{
    BindingInfo, BindingKind, Discriminant, ParamMode, ScopeId, TirBuilder, TirData, TirParam,
    TirTag, TypedMatchArm, TypedMatchBody,
};
use crate::types::InternPool;

fn placeless_declaration_fixture() -> (Flow, InternPool, TirRef, ExtraRange) {
    let mut pool = InternPool::new();
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let copy = b.register_binding(BindingInfo::new(
        pool.intern_str("copy"),
        int,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(1),
        Span::EMPTY,
    ));
    let local = b.register_binding(BindingInfo::new(
        pool.intern_str("local"),
        int,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(0),
        Span::EMPTY,
    ));
    let initial = b.int_const(1, int, Span::EMPTY);
    let declaration = b.var_decl(local, false, int, initial, Span::EMPTY);
    let payload = b.int_const(2, int, Span::EMPTY);
    let scrutinee = b.struct_lit(pair, &[(0, payload)], Span::EMPTY);
    let match_ = b.match_expr(
        scrutinee,
        pool.void(),
        &[TypedMatchArm {
            span: Span::EMPTY,
            discriminant: Discriminant::Wildcard,
            bindings: &[crate::tir::MatchBinding {
                field_index: 0,
                id: copy,
                ty: int,
            }],
            guards: &[],
            body: TypedMatchBody::Stmts(&[]),
        }],
        Span::EMPTY,
    );
    let mut tir = b.with_layout_context(&pool).finish(&[declaration, match_]);
    let declaration_range = match tir.inst(declaration).data {
        TirData::Extra(range) => range,
        _ => unreachable!(),
    };
    let replacement = ExtraRange {
        offset: tir.extra.len() as u32,
        len: declaration_range.len,
    };
    let mut words = tir.extra[declaration_range.as_range()].to_vec();
    words[0] = copy.raw();
    tir.extra.extend_from_slice(&words);
    let flow = Flow::build(&tir, &pool);
    (flow, pool, declaration, replacement)
}

#[test]
fn placeless_declaration_write_is_rejected_without_changing_original_metadata() {
    let (flow, pool, declaration, replacement) = placeless_declaration_fixture();
    let declaration = ValueId::from_tir(declaration);
    let place = flow.local_of_decl(declaration).expect("local place");
    let before_write = flow.facts_of(declaration).and_then(|facts| facts.write);
    let before_writes = flow.place_writes(place).to_vec();
    assert!(before_write.is_some());

    let error = flow
        .transform()
        .replace_value(declaration, TirData::Extra(replacement))
        .finish(&pool)
        .expect_err("a registered place-less binding cannot receive a declaration write");
    assert!(
        error.contains("place") || error.contains("write"),
        "{error}"
    );
    assert_eq!(
        flow.facts_of(declaration).and_then(|facts| facts.write),
        before_write
    );
    assert_eq!(flow.place_writes(place), before_writes);
    flow.require_available(&pool).unwrap();
}

fn field_write_fixture() -> (Flow, InternPool, TirRef, TirRef, TirRef) {
    let mut pool = InternPool::new();
    let int = pool.int();
    let field = pool.intern_str("field");
    let pair = pool.anon_struct(&[(field, int)]);
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let local = b.register_binding(BindingInfo::new(
        pool.intern_str("local"),
        pair,
        BindingKind::Local {
            mutable: true,
            borrowed: false,
        },
        ScopeId::from_index(0),
        Span::EMPTY,
    ));
    let initial = b.int_const(1, int, Span::EMPTY);
    let aggregate = b.struct_lit(pair, &[(0, initial)], Span::EMPTY);
    let declaration = b.var_decl(local, true, pair, aggregate, Span::EMPTY);
    let other_value = b.int_const(2, int, Span::EMPTY);
    let other_aggregate = b.struct_lit(pair, &[(0, other_value)], Span::EMPTY);
    let other_stmt = b.unary(TirTag::ExprStmt, pool.void(), other_aggregate, Span::EMPTY);
    let owner = b.var(local, pair, Span::EMPTY);
    let target = b.field_access(owner, 0, int, Span::EMPTY);
    let value = b.int_const(3, int, Span::EMPTY);
    let assignment = b.field_assign(target, value, int, Span::EMPTY);
    let tir = b.finish(&[declaration, other_stmt, assignment]);
    let flow = Flow::build(&tir, &pool);
    (flow, pool, target, other_aggregate, assignment)
}

#[test]
fn field_write_without_a_place_is_rejected_without_changing_original_metadata() {
    let (flow, pool, target, aggregate, assignment) = field_write_fixture();
    let target = ValueId::from_tir(target);
    let assignment = ValueId::from_tir(assignment);
    let place = flow
        .facts_of(assignment)
        .and_then(|facts| facts.write)
        .unwrap()
        .place;
    let before_write = flow.facts_of(assignment).and_then(|facts| facts.write);
    let before_writes = flow.place_writes(place).to_vec();

    let error = flow
        .transform()
        .replace_value(
            target,
            TirData::FieldAccess {
                object: ValueId::from_tir(aggregate),
                field_index: 0,
            },
        )
        .finish(&pool)
        .expect_err("a field write needs a resolvable base place");
    assert!(error.contains("place") || error.contains("base"), "{error}");
    assert_eq!(
        flow.facts_of(assignment).and_then(|facts| facts.write),
        before_write
    );
    assert_eq!(flow.place_writes(place), before_writes);
    flow.require_available(&pool).unwrap();
}

#[test]
fn logical_join_results_can_share_a_branch_source() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let lhs = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let first_rhs = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let first = b.binary(TirTag::BoolAnd, pool.bool_(), lhs, first_rhs, Span::EMPTY);
    let first_stmt = b.unary(TirTag::ExprStmt, void, first, Span::EMPTY);
    let second_lhs = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let second_rhs = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let second = b.binary(
        TirTag::BoolAnd,
        pool.bool_(),
        second_lhs,
        second_rhs,
        Span::EMPTY,
    );
    let second_stmt = b.unary(TirTag::ExprStmt, void, second, Span::EMPTY);
    let tir = b
        .with_layout_context(&pool)
        .finish(&[first_stmt, second_stmt]);
    let mut edited = Flow::build(&tir, &pool);
    let first_join = edited.joins[0].clone();
    let second_join = edited.joins[1].clone();
    let first_args =
        edited.join_args[first_join.args.start as usize..first_join.args.end as usize].to_vec();
    let second_args =
        edited.join_args[second_join.args.start as usize..second_join.args.end as usize].to_vec();
    let source = first_args[0].source;
    let second_source = second_args[0].source;
    let second_rhs_source = second_args[1].source;
    let shared = ValueId::from_tir(lhs);
    let second_rhs = ValueId::from_tir(second_rhs);
    edited.values.instructions[second.index()].data = TirData::BinOp {
        lhs: shared,
        rhs: second_rhs,
    };
    edited.terms[source.0 as usize] = Terminator::Branch {
        cond: shared,
        then_: first_join.target,
        else_: second_join.target,
    };
    edited.terms[second_source.0 as usize] = Terminator::Goto {
        target: second_rhs_source,
    };
    edited.join_args = vec![
        JoinArg {
            value: shared,
            source,
        },
        JoinArg {
            value: shared,
            source,
        },
        JoinArg {
            value: second_rhs,
            source: second_rhs_source,
        },
    ];
    edited.joins[0].args = 0..1;
    edited.joins[1].args = 1..3;

    let updated = edited
        .transform()
        .finish(&pool)
        .expect("distinct logical results may share a source edge");
    let uses = updated.uses_of(shared);
    assert_eq!(uses.len(), 4);
    for result in [first_join.result, second_join.result] {
        assert!(uses.contains(&UseSite {
            user: result,
            kind: UseKind::Terminator,
        }));
        assert!(uses.contains(&UseSite {
            user: result,
            kind: UseKind::JoinArgument { source },
        }));
    }
    updated.require_available(&pool).unwrap();
}

#[test]
fn parameter_uses_include_operands_and_terminators() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let param = TirParam::new(
        crate::tir::BindingId::from_index(0),
        pool.intern_str("x"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut b = TirBuilder::new(main, vec![param], int, Span::EMPTY);
    let read = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, read, one, Span::EMPTY);
    let return_read = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, return_read, Span::EMPTY);
    let tir = b.finish(&[sum, ret]);
    let mut edited = Flow::build(&tir, &pool);
    edited.values.instructions[sum.index()].data = TirData::BinOp {
        lhs: ValueId::param(0),
        rhs: ValueId::from_tir(one),
    };
    edited.values.instructions[ret.index()].data = TirData::UnOp(ValueId::param(0));
    for term in &mut edited.terms {
        if let Terminator::Return { value } = term {
            *value = ValueId::param(0);
        }
    }
    let flow = edited
        .transform()
        .finish(&pool)
        .expect("parameter operands and return values are available");

    assert_eq!(
        flow.uses_of(ValueId::param(0)),
        &[
            UseSite {
                user: ValueId::from_tir(sum),
                kind: UseKind::Operand { index: 0 },
            },
            UseSite {
                user: ValueId::from_tir(ret),
                kind: UseKind::Terminator,
            },
        ]
    );
}

fn malformed_mutation_fixture() -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let value = b.int_const(1, int, Span::EMPTY);
    let declaration = crate::tir::test_bindings::var_decl(
        &mut b,
        pool.intern_str("local"),
        true,
        int,
        value,
        Span::EMPTY,
    );
    let argument = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let call = b.call(
        crate::declaration::DeclId::NONE,
        pool.intern_str("callee"),
        &[argument],
        &[ParamMode::Inout],
        pool.void(),
        Span::EMPTY,
    );
    let statement = b.unary(TirTag::ExprStmt, pool.void(), call, Span::EMPTY);
    let tir = b.finish(&[declaration, statement]);
    let mut flow = Flow::build(&tir, &pool);
    let step = flow.step_index_of(call).expect("call step") as usize;
    flow.steps[step].facts.mutations = Some(ExtraRange {
        offset: 0,
        len: u32::MAX,
    });
    (flow, pool)
}

#[test]
fn excessive_mutation_range_is_rejected_before_allocation() {
    let (flow, pool) = malformed_mutation_fixture();
    let error = flow
        .transform()
        .finish(&pool)
        .expect_err("an excessive mutation range must fail before capacity allocation");
    assert!(error.contains("out of bounds"), "{error}");
}

#[test]
fn parameters_have_no_statement_root() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let param = TirParam::new(
        crate::tir::BindingId::from_index(0),
        pool.intern_str("x"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut b = TirBuilder::new(main, vec![param], int, Span::EMPTY);
    let read = b.var(crate::tir::BindingId::from_index(0), int, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, read, Span::EMPTY);
    let tir = b.finish(&[ret]);
    let flow = Flow::build(&tir, &pool);
    assert_eq!(flow.statement_root(ValueId::param(0)), None);
}

#[test]
fn nested_statements_restore_the_enclosing_statement_root() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let void = pool.void();
    let mut b = TirBuilder::new(main, vec![], void, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let nested_value = b.int_const(1, pool.int(), Span::EMPTY);
    let nested_stmt = b.unary(TirTag::ExprStmt, void, nested_value, Span::EMPTY);
    let elif_cond = b.bool_const(false, pool.bool_(), Span::EMPTY);
    let if_stmt = b.if_stmt(
        cond,
        &[nested_stmt],
        &[(elif_cond, Vec::new())],
        None,
        void,
        Span::EMPTY,
    );
    let tir = b.finish(&[if_stmt]);
    let flow = Flow::build(&tir, &pool);
    let if_stmt = ValueId::from_tir(if_stmt);
    let nested_stmt = ValueId::from_tir(nested_stmt);

    assert_eq!(flow.statement_root(ValueId::from_tir(cond)), Some(if_stmt));
    assert_eq!(
        flow.statement_root(ValueId::from_tir(elif_cond)),
        Some(if_stmt)
    );
    assert_eq!(
        flow.statement_root(ValueId::from_tir(nested_value)),
        Some(nested_stmt)
    );
    assert_eq!(flow.statement_root(nested_stmt), Some(nested_stmt));
    assert_eq!(flow.statement_root(if_stmt), Some(if_stmt));
    assert!(flow.is_statement_root(nested_stmt));
    assert!(!flow.is_statement_root(ValueId::from_tir(nested_value)));
}

fn branch_write_fixture() -> (Flow, InternPool, TirRef, TirRef, TirRef) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let bool_ty = pool.bool_();
    let param = TirParam::new(
        crate::tir::BindingId::from_index(0),
        pool.intern_str("value"),
        int,
        ParamMode::Borrow,
        Span::EMPTY,
    );
    let mut b = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let outer = crate::tir::test_bindings::declare(&mut b, pool.intern_str("outer"), int, true);
    let outer_zero = b.int_const(0, int, Span::EMPTY);
    let outer_decl = b.var_decl(outer, true, int, outer_zero, Span::EMPTY);
    let inner = crate::tir::test_bindings::declare(&mut b, pool.intern_str("inner"), int, true);
    let inner_zero = b.int_const(1, int, Span::EMPTY);
    let inner_decl = b.var_decl(inner, true, int, inner_zero, Span::EMPTY);
    let condition = b.bool_const(true, bool_ty, Span::EMPTY);
    let if_inst = b.if_stmt(
        condition,
        &[inner_decl],
        &[],
        None,
        pool.void(),
        Span::EMPTY,
    );
    let assignment_zero = b.int_const(0, int, Span::EMPTY);
    let assignment = b.assign(outer, int, assignment_zero, Span::EMPTY);
    let inner_replacement = b.assign(inner, int, TirRef::param(0), Span::EMPTY);
    let outer_replacement = b.assign(outer, int, TirRef::param(0), Span::EMPTY);
    let tir = b.finish(&[outer_decl, if_inst, assignment]);
    (
        Flow::build(&tir, &pool),
        pool,
        assignment,
        inner_replacement,
        outer_replacement,
    )
}

#[test]
fn assignment_rejects_a_declaration_that_does_not_dominate_the_write() {
    let (flow, pool, assignment, inner_replacement, _) = branch_write_fixture();
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(assignment),
            flow.values.inst(ValueId::from_tir(inner_replacement)).data,
        )
        .finish(&pool)
        .expect_err("an arm-local declaration cannot be written after the join");
    assert!(error.contains("dominate"), "{error}");
}

#[test]
fn assignment_accepts_a_declaration_that_dominates_the_write() {
    let (flow, pool, assignment, _, outer_replacement) = branch_write_fixture();
    flow.transform()
        .replace_value(
            ValueId::from_tir(assignment),
            flow.values.inst(ValueId::from_tir(outer_replacement)).data,
        )
        .finish(&pool)
        .expect("a pre-branch declaration dominates the rewritten assignment");
}

#[test]
fn declaration_rewrite_cannot_change_instruction_identity() {
    let mut pool = InternPool::new();
    let int = pool.int();
    let main = pool.intern_str("main");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let first = builder.register_binding(BindingInfo::new(
        pool.intern_str("first"),
        int,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(0),
        Span::EMPTY,
    ));
    let second = builder.register_binding(BindingInfo::new(
        pool.intern_str("second"),
        int,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(0),
        Span::EMPTY,
    ));
    let one = builder.int_const(1, int, Span::EMPTY);
    let first_declaration = builder.var_decl(first, false, int, one, Span::EMPTY);
    let two = builder.int_const(2, int, Span::EMPTY);
    let second_declaration = builder.var_decl(second, false, int, two, Span::EMPTY);
    let tir = builder.finish(&[second_declaration, first_declaration]);
    let flow = Flow::build(&tir, &pool);
    let error = flow
        .transform()
        .replace_value(
            ValueId::from_tir(first_declaration),
            flow.values()
                .inst(ValueId::from_tir(second_declaration))
                .data,
        )
        .finish(&pool)
        .expect_err("a declaration must retain its instruction identity");
    assert!(error.contains("declaration"), "{error}");
    flow.require_available(&pool)
        .expect("the original Flow must remain usable after rejected publication");
    let home = flow
        .local_of_decl(first_declaration)
        .expect("original home");
    assert!(matches!(
        flow.place(home),
        crate::flow::Place::Local { decl, .. } if *decl == ValueId::from_tir(first_declaration)
    ));
}
