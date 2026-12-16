use super::*;
use crate::tir::test_bindings::*;
use crate::types::{EnumVariantDef, StructFlags, VariantKind};

fn sp() -> Span {
    Span::EMPTY
}

#[test]
fn binding_ids_have_body_local_dense_indices() {
    let first = BindingId::from_index(0);
    let second = BindingId::from_index(1);
    assert_eq!(first.raw(), 0);
    assert_eq!(second.raw(), 1);
    assert_eq!(first.index(), 0);
    assert_eq!(second.index(), 1);
    let scope = ScopeId::from_index(2);
    assert_eq!(scope.raw(), 2);
    assert_eq!(scope.index(), 2);
}

#[test]
fn binding_table_rejects_out_of_range_id() {
    let mut pool = InternPool::new();
    let table = BindingTable::new(vec![BindingInfo::new(
        pool.intern_str("value"),
        pool.int(),
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(0),
        Span::EMPTY,
    )]);
    let error = table.require(BindingId::from_index(1)).unwrap_err();
    assert!(error.contains("unregistered binding"));
}

#[test]
fn binding_table_retrieves_metadata() {
    let mut pool = InternPool::new();
    let name = pool.intern_str("value");
    let ty = pool.int();
    let scope = ScopeId::from_index(0);
    let table = BindingTable::new(vec![BindingInfo::new(
        name,
        ty,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        scope,
        Span::EMPTY,
    )]);

    assert_eq!(table.len(), 1);
    let info = table
        .get(BindingId::from_index(0))
        .expect("binding must be registered");
    assert_eq!(info.name, name);
    assert_eq!(info.ty, ty);
    assert!(matches!(
        &info.kind,
        BindingKind::Local {
            mutable: false,
            borrowed: false
        }
    ));
    assert_eq!(info.scope, scope);
    assert_eq!(info.span, Span::EMPTY);
    assert!(table.get(BindingId::from_index(1)).is_none());
}

#[test]
fn tir_binding_wire_rejects_unregistered_id() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), sp()).with_layout_context(&pool);
    let read = builder.var(BindingId::from_index(99), pool.int(), sp());
    let statement = builder.unary(TirTag::ExprStmt, pool.void(), read, sp());
    let tir = builder.finish(&[statement]);

    let error = tir.require_bindings().expect_err("invalid ID must fail");
    assert!(error.contains("unregistered binding 99"), "{error}");
}

#[test]
fn tirref_option_is_one_word() {
    assert_eq!(
        std::mem::size_of::<Option<TirRef>>(),
        std::mem::size_of::<u32>()
    );
}

#[test]
fn param_ref_predicates() {
    let p = TirRef::param(3);
    assert!(p.is_param());
    assert_eq!(p.as_param_index(), Some(3));
    let real = TirRef::from_raw(7);
    assert!(!real.is_param());
    assert_eq!(real.as_param_index(), None);
}

#[test]
fn builder_layout_context_allows_initial_binding_and_same_pool_reuse() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let mut builder = TirBuilder::new(main, vec![], pool.void(), sp())
        .with_layout_context(&pool)
        .with_layout_context(&pool);
    let end = builder.return_void(pool.void(), sp());
    let tir = builder.finish(&[end]);

    assert!(tir.require_layout(&pool).is_ok());
}

#[test]
#[should_panic]
fn builder_layout_context_rejects_rebinding_to_a_different_pool() {
    let mut producer = InternPool::new();
    let other = InternPool::new();
    let main = producer.intern_str("main");
    let builder =
        TirBuilder::new(main, vec![], producer.void(), sp()).with_layout_context(&producer);

    let _ = builder.with_layout_context(&other);
}

#[test]
fn borrowed_struct_lit_view_iterates_canonical_fields() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let first = b.int_const(1, int_ty, sp());
    let second = b.int_const(2, int_ty, sp());
    let lit = b.struct_lit(int_ty, &[(0, first), (1, second)], sp());
    let tir = b.finish(&[lit]);

    let view = tir.struct_lit_view(lit);
    assert_eq!(view.ty, int_ty);
    assert_eq!(
        view.fields().collect::<Vec<_>>(),
        vec![(0, first), (1, second)]
    );
}

#[test]
#[should_panic(expected = "Tir::inst called with a param sentinel ref")]
fn inst_rejects_param_sentinel_with_clear_message() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let lit = b.int_const(1, int_ty, sp());
    let tir = b.finish(&[lit]);
    let _ = tir.inst(TirRef::param(0));
}

#[test]
#[should_panic(expected = "Tir::span called with a param sentinel ref")]
fn span_rejects_param_sentinel_with_clear_message() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let lit = b.int_const(1, int_ty, sp());
    let tir = b.finish(&[lit]);
    let _ = tir.span(TirRef::param(0));
}

#[test]
#[should_panic(expected = "TirRef raw must be non-zero")]
fn from_raw_zero_rejected_at_construction() {
    // Slot 0 is the reserved arena sentinel; the NonZeroU32
    // newtype makes a raw-0 ref unconstructible, so `Tir::inst` /
    // `Tir::span` need no nonzero guard of their own.
    let _ = TirRef::from_raw(0);
}

#[test]
fn build_simple_function_and_dump() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let lit1 = b.int_const(1, int_ty, sp());
    let lit2 = b.int_const(2, int_ty, sp());
    let add = b.binary(TirTag::IAdd, int_ty, lit1, lit2, sp());
    let ret = b.unary(TirTag::Return, pool.void(), add, sp());
    let tir = b.finish(&[ret]);

    assert_eq!(tir.body_stmts().into_iter().collect::<Vec<_>>(), vec![ret]);
    let out = format!("{}", dump(std::slice::from_ref(&tir), &pool));
    assert!(out.contains("fn main() -> int"));
    assert!(out.contains("= iconst 1"));
    assert!(out.contains("= iadd %"));
    assert!(out.contains("= ret %"));
}

#[test]
fn call_payload_round_trips() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let foo = pool.intern_str("foo");
    let main = pool.intern_str("main");
    let callee = crate::declaration::DeclId::from_raw_parts(3, 9);

    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let a = b.int_const(1, int_ty, sp());
    let bb = b.int_const(2, int_ty, sp());
    // Mixed modes: first arg borrowed, second moved — exercises both
    // encodings through the extra arena and back through CallView.
    let modes = [ParamMode::Borrow, ParamMode::Move];
    let call = b.call(callee, foo, &[a, bb], &modes, int_ty, sp());
    let ret = b.unary(TirTag::Return, pool.void(), call, sp());
    let tir = b.finish(&[ret]);

    let view = tir.call_view(call);
    assert_eq!(view.callee, Some(callee));
    assert_eq!(view.name, foo);
    assert_eq!(view.args.iter().collect::<Vec<_>>(), vec![a, bb]);
    assert_eq!(
        view.modes.iter().collect::<Vec<_>>(),
        vec![ParamMode::Borrow, ParamMode::Move]
    );
}

#[test]
fn param_mode_from_u32_is_strict() {
    for (word, mode) in [
        (0, ParamMode::Borrow),
        (1, ParamMode::Move),
        (2, ParamMode::Inout),
    ] {
        assert_eq!(ParamMode::from_u32(word), Some(mode));
        assert_eq!(mode.to_u32(), word);
    }
    assert_eq!(ParamMode::from_u32(3), None);
    assert_eq!(ParamMode::from_u32(u32::MAX), None);
}

#[test]
fn fallible_call_decoder_rejects_invalid_modes() {
    fn call_with_mode(mode: u32) -> bool {
        let (context, index) = crate::declaration::DeclId::BUILTIN.raw_parts();
        call_extra::try_decode(&[context, index, 7, 1, 1, mode]).is_some()
    }

    assert!(!call_with_mode(3));
    for mode in [0, 1, 2] {
        assert!(call_with_mode(mode), "mode {mode} must be accepted");
    }
}

#[test]
#[should_panic(expected = "call_extra mode word 99")]
fn call_view_panics_on_corrupt_mode_word() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let foo = pool.intern_str("foo");
    let main = pool.intern_str("main");

    let callee = crate::declaration::DeclId::from_raw_parts(3, 9);
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let a = b.int_const(1, int_ty, sp());
    let call = b.call(callee, foo, &[a], &[ParamMode::Borrow], int_ty, sp());
    let ret = b.unary(TirTag::Return, pool.void(), call, sp());
    let mut tir = b.finish(&[ret]);

    // Corrupt the single mode word in the extra arena.
    let inst = tir.inst(call);
    let TirData::Extra(rng) = inst.data else {
        panic!("Call must carry TirData::Extra")
    };
    let mode_idx = rng.as_range().start + 5;
    tir.extra[mode_idx] = 99;

    let _ = tir.call_view(call).modes.iter().next();
}

#[test]
fn var_decl_round_trips() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let x = pool.intern_str("x");
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let init = b.int_const(42, int_ty, sp());
    let decl = var_decl(&mut b, x, true, int_ty, init, sp());
    let zero = b.int_const(0, int_ty, sp());
    let ret = b.unary(TirTag::Return, pool.void(), zero, sp());
    let tir = b.finish(&[decl, ret]);

    let v = tir.var_decl_view(decl);
    assert_eq!(tir.binding_name(v.id), x);
    assert!(v.mutable);
    assert_eq!(v.initializer, init);
    assert_eq!(tir.inst(decl).ty, int_ty);
}

#[test]
fn var_decl_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let name = StringId::from_raw(7);
    let init = TirRef::from_raw(13);

    let decl = var_decl(&mut b, name, true, int_ty, init, sp());
    let TirData::Extra(range) = b.instructions[decl.index()].data else {
        panic!("VarDecl must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 3 });
    assert_eq!(&b.extra[5..8], &[0, 1, 13]);
    assert_eq!(b.extra.len(), 8);

    let decl2 = var_decl(&mut b, name, false, int_ty, init, sp());
    let TirData::Extra(range2) = b.instructions[decl2.index()].data else {
        panic!("VarDecl must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 8, len: 3 });
    assert_eq!(&b.extra[8..11], &[1, 0, 13]);
}

#[test]
fn var_decl_decode_fixture() {
    // Literal words, never encoder output: the payload words are
    // replaced with independent literals before the view reads them.
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let dummy = b.int_const(0, int_ty, sp());
    let x = pool.intern_str("x");
    let decl = var_decl(&mut b, x, false, int_ty, dummy, sp());
    let mut tir = b.finish(&[decl]);

    let TirData::Extra(range) = tir.inst(decl).data else {
        panic!("VarDecl must carry TirData::Extra");
    };
    let start = range.as_range().start;
    tir.extra[start] = 7; // binding ID
    tir.extra[start + 1] = 1; // mutable
    tir.extra[start + 2] = 13; // initializer

    let v = tir.var_decl_view(decl);
    assert_eq!(v.id, BindingId::from_index(7));
    assert!(v.mutable);
    assert_eq!(v.initializer, TirRef::from_raw(13));
}

fn shell_with(extra_words: &[u32], tag: TirTag, len: u32) -> (Tir, TirRef) {
    // Build a minimal single-instruction `Tir` whose payload is the
    // caller-supplied literal words — never encoder output.
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let zero = b.int_const(0, int_ty, sp());
    let mut tir = b.finish(&[zero]);
    let start = tir.extra.len() as u32;
    tir.extra.extend_from_slice(extra_words);
    tir.instructions.push(TypedInst {
        tag,
        ty: int_ty,
        data: TirData::Extra(ExtraRange { offset: start, len }),
    });
    tir.spans.push(sp());
    let r = TirRef::from_raw((tir.instructions.len() - 1) as u32);
    (tir, r)
}

#[test]
fn assign_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let name = StringId::from_raw(7);
    let value = TirRef::from_raw(13);

    let r = assign(&mut b, name, int_ty, value, sp());
    let TirData::Extra(range) = b.instructions[r.index()].data else {
        panic!("Assign must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 2 });
    assert_eq!(&b.extra[5..7], &[0, 13]);
    assert_eq!(b.instructions[r.index()].ty, int_ty);

    let (tir, r) = shell_with(&[7, 13], TirTag::Assign, 2);
    let v = tir.assign_view(r);
    assert_eq!(v.id, BindingId::from_index(7));
    assert_eq!(v.value, value);
}

#[test]
fn compound_assign_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let name = StringId::from_raw(7);
    let value = TirRef::from_raw(13);

    let r = compound_assign(&mut b, name, CompoundOp::Sub, int_ty, value, sp());
    let TirData::Extra(range) = b.instructions[r.index()].data else {
        panic!("CompoundAssign must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 3 });
    assert_eq!(&b.extra[5..8], &[0, 1, 13]);

    let (tir, r) = shell_with(&[7, 1, 13], TirTag::CompoundAssign, 3);
    let v = tir.compound_assign_view(r);
    assert_eq!(v.id, BindingId::from_index(7));
    assert!(matches!(v.op, CompoundOp::Sub));
    assert_eq!(v.value, value);
}

#[test]
fn field_assign_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let target = TirRef::from_raw(21);
    let value = TirRef::from_raw(22);

    let r = b.field_assign(target, value, int_ty, sp());
    let TirData::Extra(range) = b.instructions[r.index()].data else {
        panic!("FieldAssign must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 2 });
    assert_eq!(&b.extra[5..7], &[21, 22]);

    let (tir, r) = shell_with(&[21, 22], TirTag::FieldAssign, 2);
    let v = tir.field_assign_view(r);
    assert_eq!(v.target, target);
    assert_eq!(v.value, value);
}

#[test]
fn compound_field_assign_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let target = TirRef::from_raw(21);
    let value = TirRef::from_raw(22);

    let r = b.compound_field_assign(target, CompoundOp::Sub, int_ty, value, sp());
    let TirData::Extra(range) = b.instructions[r.index()].data else {
        panic!("CompoundFieldAssign must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 3 });
    assert_eq!(&b.extra[5..8], &[21, 1, 22]);

    let (tir, r) = shell_with(&[21, 1, 22], TirTag::CompoundFieldAssign, 3);
    let v = tir.compound_field_assign_view(r);
    assert_eq!(v.target, target);
    assert!(matches!(v.op, CompoundOp::Sub));
    assert_eq!(v.value, value);
}

#[test]
fn call_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let callee = crate::declaration::DeclId::from_raw_parts(11, 12);
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let name = StringId::from_raw(7);
    let arg1 = TirRef::from_raw(31);
    let arg2 = TirRef::from_raw(32);

    let empty = b.call(callee, name, &[], &[], int_ty, sp());
    let TirData::Extra(range) = b.instructions[empty.index()].data else {
        panic!("Call must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 4 });
    assert_eq!(&b.extra[5..9], &[11, 12, 7, 0]);

    let pop = b.call(
        callee,
        name,
        &[arg1, arg2],
        &[ParamMode::Move, ParamMode::Inout],
        int_ty,
        sp(),
    );
    let TirData::Extra(range2) = b.instructions[pop.index()].data else {
        panic!("Call must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 9, len: 8 });
    assert_eq!(&b.extra[9..17], &[11, 12, 7, 2, 31, 32, 1, 2]);

    let borrow = b.call(callee, name, &[arg1], &[ParamMode::Borrow], int_ty, sp());
    let TirData::Extra(range3) = b.instructions[borrow.index()].data else {
        panic!("Call must carry TirData::Extra");
    };
    assert_eq!(range3, ExtraRange { offset: 17, len: 6 });
    assert_eq!(&b.extra[17..23], &[11, 12, 7, 1, 31, 0]);

    let builtin = b.builtin_call(name, &[arg1], &[ParamMode::Borrow], int_ty, sp());
    let TirData::Extra(range4) = b.instructions[builtin.index()].data else {
        panic!("Call must carry TirData::Extra");
    };
    assert_eq!(range4, ExtraRange { offset: 23, len: 6 });
    assert_eq!(&b.extra[23..29], &[0, u32::MAX - 1, 7, 1, 31, 0]);

    let (tir, r) = shell_with(&[11, 12, 7, 2, 31, 32, 1, 2], TirTag::Call, 8);
    let v = tir.call_view(r);
    assert_eq!(v.callee, Some(callee));
    assert_eq!(v.name, name);
    assert_eq!(v.args.len(), 2);
    assert_eq!(v.args.at(1), arg2);
    assert_eq!(v.modes.len(), 2);
    assert_eq!(v.modes.at(0), ParamMode::Move);
    assert_eq!(v.modes.at(1), ParamMode::Inout);

    let (tir, r) = shell_with(&[11, 12, 7, 0], TirTag::Call, 4);
    let v = tir.call_view(r);
    assert_eq!(v.callee, Some(callee));
    assert_eq!(v.args.len(), 0);
    assert_eq!(v.modes.len(), 0);

    let (tir, r) = shell_with(&[0, u32::MAX - 1, 7, 1, 31, 0], TirTag::Call, 6);
    assert_eq!(tir.call_view(r).callee, None);
}

#[test]
fn while_loop_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let cond = TirRef::from_raw(11);
    let s1 = TirRef::from_raw(21);
    let s2 = TirRef::from_raw(22);

    let empty = b.while_loop(cond, &[], int_ty, sp());
    let TirData::Extra(range) = b.instructions[empty.index()].data else {
        panic!("WhileLoop must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 2 });
    assert_eq!(&b.extra[5..7], &[11, 0]);

    let pop = b.while_loop(cond, &[s1, s2], int_ty, sp());
    let TirData::Extra(range2) = b.instructions[pop.index()].data else {
        panic!("WhileLoop must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 7, len: 4 });
    assert_eq!(&b.extra[7..11], &[11, 2, 21, 22]);

    let (tir, r) = shell_with(&[11, 2, 21, 22], TirTag::WhileLoop, 4);
    let v = tir.while_loop_view(r);
    assert_eq!(v.cond, cond);
    assert_eq!(v.body.len(), 2);
    assert_eq!(v.body.at(1), s2);
    assert_eq!(tir.while_loop_body_view(r).len(), 2);

    let (tir, r) = shell_with(&[11, 0], TirTag::WhileLoop, 2);
    let v = tir.while_loop_view(r);
    assert_eq!(v.body.len(), 0);
    assert_eq!(tir.while_loop_body_view(r).len(), 0);
}

#[test]
fn for_range_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let var_name = StringId::from_raw(7);
    let start = TirRef::from_raw(5);
    let end = TirRef::from_raw(9);
    let s1 = TirRef::from_raw(21);
    let s2 = TirRef::from_raw(22);

    let empty_id = declare(&mut b, var_name, int_ty, false);
    let empty = for_range(&mut b, empty_id, start, end, &[], int_ty, sp());
    let TirData::Extra(range) = b.instructions[empty.index()].data else {
        panic!("ForRange must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 4 });
    assert_eq!(&b.extra[5..9], &[0, 5, 9, 0]);

    let pop_id = declare(&mut b, var_name, int_ty, false);
    let pop = for_range(&mut b, pop_id, start, end, &[s1, s2], int_ty, sp());
    let TirData::Extra(range2) = b.instructions[pop.index()].data else {
        panic!("ForRange must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 9, len: 6 });
    assert_eq!(&b.extra[9..15], &[1, 5, 9, 2, 21, 22]);

    let (tir, r) = shell_with(&[7, 5, 9, 2, 21, 22], TirTag::ForRange, 6);
    let v = tir.for_range_view(r);
    assert_eq!(v.id, BindingId::from_index(7));
    assert_eq!(v.start, start);
    assert_eq!(v.end, end);
    assert_eq!(v.body.len(), 2);
    assert_eq!(tir.for_range_body_view(r).at(0), s1);

    let (tir, r) = shell_with(&[7, 5, 9, 0], TirTag::ForRange, 4);
    let v = tir.for_range_view(r);
    assert_eq!(v.body.len(), 0);
    assert_eq!(tir.for_range_body_view(r).len(), 0);
}

#[test]
fn struct_lit_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let ty = TypeId::from_raw(3);
    let value = TirRef::from_raw(31);

    let one = b.struct_lit(ty, &[(0, value)], sp());
    let TirData::Extra(range) = b.instructions[one.index()].data else {
        panic!("StructLit must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 4 });
    assert_eq!(&b.extra[5..9], &[3, 1, 0, 31]);

    let empty = b.struct_lit(ty, &[], sp());
    let TirData::Extra(range2) = b.instructions[empty.index()].data else {
        panic!("StructLit must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 9, len: 2 });
    assert_eq!(&b.extra[9..11], &[3, 0]);

    let (tir, r) = shell_with(&[3, 1, 0, 31], TirTag::StructLit, 4);
    let v = tir.struct_lit_view(r);
    assert_eq!(v.ty, ty);
    assert_eq!(v.fields().collect::<Vec<_>>(), vec![(0, value)]);

    let (tir, r) = shell_with(&[3, 0], TirTag::StructLit, 2);
    let v = tir.struct_lit_view(r);
    assert_eq!(v.fields().count(), 0);
}

#[test]
fn checked_struct_decoder_requires_canonical_field_order() {
    assert!(struct_lit_extra::try_decode(&[3, 0]).is_some());
    assert!(struct_lit_extra::try_decode(&[3, 1, 0, 31]).is_some());
    assert!(struct_lit_extra::try_decode(&[3, 2, 0, 31, 1, 32]).is_some());
    assert!(struct_lit_extra::try_decode(&[3, 2, 1, 32, 0, 31]).is_none());
    assert!(struct_lit_extra::try_decode(&[3, 2, 0, 31, 0, 32]).is_none());
}

#[test]
fn enum_lit_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let ty = TypeId::from_raw(3);
    let w = TirRef::from_raw(21);
    let h = TirRef::from_raw(22);

    let two = b.enum_lit(ty, 1, false, &[(0, w), (1, h)], sp());
    let TirData::Extra(range) = b.instructions[two.index()].data else {
        panic!("EnumLit must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 8 });
    assert_eq!(&b.extra[5..13], &[3, 1, 2, 0, 0, 21, 1, 22]);

    let unit = b.enum_lit(ty, 1, false, &[], sp());
    let TirData::Extra(range2) = b.instructions[unit.index()].data else {
        panic!("EnumLit must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 13, len: 4 });
    assert_eq!(&b.extra[13..17], &[3, 1, 0, 0]);

    let pos = b.enum_lit(ty, 1, true, &[(0, w)], sp());
    let TirData::Extra(range3) = b.instructions[pos.index()].data else {
        panic!("EnumLit must carry TirData::Extra");
    };
    assert_eq!(range3, ExtraRange { offset: 17, len: 6 });
    assert_eq!(&b.extra[17..23], &[3, 1, 1, 1, 0, 21]);

    let (tir, r) = shell_with(&[3, 1, 2, 0, 0, 21, 1, 22], TirTag::EnumLit, 8);
    let v = tir.enum_lit_view(r);
    assert_eq!(v.ty, ty);
    assert_eq!(v.variant_index, 1);
    assert!(!v.positional);
    assert_eq!(v.fields().collect::<Vec<_>>(), vec![(0, w), (1, h)]);

    let (tir, r) = shell_with(&[3, 1, 0, 0], TirTag::EnumLit, 4);
    let v = tir.enum_lit_view(r);
    assert_eq!(v.fields().count(), 0);

    let (tir, r) = shell_with(&[3, 1, 1, 1, 0, 21], TirTag::EnumLit, 6);
    let v = tir.enum_lit_view(r);
    assert!(v.positional);
    assert_eq!(v.fields().collect::<Vec<_>>(), vec![(0, w)]);
}

#[test]
fn destructure_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let rhs = b.int_const(7, int_ty, sp());
    let fty1 = TypeId::from_raw(3);
    let fty2 = TypeId::from_raw(4);
    let fields = [(0u32, None, fty1), (1, Some(StringId::from_raw(0)), fty2)];

    let r = destructure(&mut b, rhs, &fields, sp());
    let TirData::Extra(range) = b.instructions[r.index()].data else {
        panic!("Destructure must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 8 });
    assert_eq!(&b.extra[5..13], &[1, 2, 0, 0, 3, 1, 1, 4]);

    let (tir, r) = shell_with(&[1, 2, 0, 0, 3, 1, 1, 4], TirTag::Destructure, 8);
    let v = tir.destructure_view(r);
    assert_eq!(v.rhs, rhs);
    assert_eq!(
        v.fields,
        vec![
            DestructureField {
                field_index: 0,
                bind: None,
                ty: fty1,
            },
            DestructureField {
                field_index: 1,
                bind: Some(BindingId::from_index(0)),
                ty: fty2,
            },
        ]
    );
}

#[test]
fn if_stmt_wire_fixture() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    b.extra.extend([0xAAAA_AAAA; 5]);
    let cond = TirRef::from_raw(11);
    let t1 = TirRef::from_raw(21);
    let c12 = TirRef::from_raw(12);
    let b22 = TirRef::from_raw(22);
    let c13 = TirRef::from_raw(13);
    let e23 = TirRef::from_raw(23);

    let no_else = b.if_stmt(cond, &[t1], &[], None, int_ty, sp());
    let TirData::Extra(range) = b.instructions[no_else.index()].data else {
        panic!("IfStmt must carry TirData::Extra");
    };
    assert_eq!(range, ExtraRange { offset: 5, len: 5 });
    assert_eq!(&b.extra[5..10], &[11, 1, 21, 0, 0]);

    let empty_else = b.if_stmt(cond, &[t1], &[], Some(&[]), int_ty, sp());
    let TirData::Extra(range2) = b.instructions[empty_else.index()].data else {
        panic!("IfStmt must carry TirData::Extra");
    };
    assert_eq!(range2, ExtraRange { offset: 10, len: 6 });
    assert_eq!(&b.extra[10..16], &[11, 1, 21, 0, 1, 0]);

    let all_empty = b.if_stmt(cond, &[], &[], None, int_ty, sp());
    let TirData::Extra(range3) = b.instructions[all_empty.index()].data else {
        panic!("IfStmt must carry TirData::Extra");
    };
    assert_eq!(range3, ExtraRange { offset: 16, len: 4 });
    assert_eq!(&b.extra[16..20], &[11, 0, 0, 0]);

    let full = b.if_stmt(
        cond,
        &[t1],
        &[(c12, vec![b22]), (c13, vec![])],
        Some(&[e23]),
        int_ty,
        sp(),
    );
    let TirData::Extra(range4) = b.instructions[full.index()].data else {
        panic!("IfStmt must carry TirData::Extra");
    };
    assert_eq!(
        range4,
        ExtraRange {
            offset: 20,
            len: 12
        }
    );
    assert_eq!(
        &b.extra[20..32],
        &[11, 1, 21, 2, 12, 1, 22, 13, 0, 1, 1, 23]
    );

    let (tir, r) = shell_with(&[11, 1, 21, 0, 0], TirTag::IfStmt, 5);
    let v = tir.if_stmt_view(r);
    assert_eq!(v.cond, cond);
    assert_eq!(v.then_stmts.len(), 1);
    assert!(v.else_stmts.is_none());
    assert_eq!(v.elif_branches.len(), 0);

    let (tir, r) = shell_with(&[11, 1, 21, 0, 1, 0], TirTag::IfStmt, 6);
    let v = tir.if_stmt_view(r);
    assert_eq!(v.else_stmts.unwrap().len(), 0);

    let (tir, r) = shell_with(
        &[11, 1, 21, 2, 12, 1, 22, 13, 0, 1, 1, 23],
        TirTag::IfStmt,
        12,
    );
    let v = tir.if_stmt_view(r);
    let elifs = v
        .elif_branches
        .iter()
        .map(|e| (e.cond, e.body.len()))
        .collect::<Vec<_>>();
    assert_eq!(elifs, vec![(c12, 1), (c13, 0)]);
    assert_eq!(v.else_stmts.unwrap().at(0), e23);
}

#[test]
fn terminates_parity_through_builder_and_tir() {
    fn case(
        f: impl FnOnce(&mut TirBuilder, TypeId, TypeId, TypeId, TypeId, StringId) -> TirRef,
    ) -> (bool, bool, bool, bool) {
        let mut pool = InternPool::new();
        let int_ty = pool.int();
        let never = pool.never();
        let void = pool.void();
        let name = pool.intern_str("x");
        let main = pool.intern_str("main");
        let mut b = TirBuilder::new(main, vec![], int_ty, sp());
        let stmt = f(&mut b, int_ty, never, void, int_ty, name);
        let r = b.block_definitely_returns(&[stmt], &pool);
        let t = b.block_definitely_terminates(&[stmt], &pool);
        let tir = b.finish(&[stmt]);
        let r2 = tir.block_definitely_returns(&[stmt], &pool);
        let t2 = tir.block_definitely_terminates(&[stmt], &pool);
        (r, t, r2, t2)
    }

    // (builder returns sense, builder terminates sense, tir returns,
    // tir terminates) — the two senses must agree across the
    // pre-finish and post-finish queries.
    let if_all = case(|b, i, _n, v, _i2, _name| {
        let c = b.int_const(0, i, sp());
        let a1 = b.int_const(1, i, sp());
        let a2 = b.int_const(2, i, sp());
        let r1 = b.unary(TirTag::Return, v, a1, sp());
        let r2 = b.unary(TirTag::Return, v, a2, sp());
        b.if_stmt(c, &[r1], &[], Some(&[r2]), i, sp())
    });
    assert_eq!(if_all, (true, true, true, true));

    let if_no_else = case(|b, i, _n, v, _i2, _name| {
        let c = b.int_const(0, i, sp());
        let a1 = b.int_const(1, i, sp());
        let r1 = b.unary(TirTag::Return, v, a1, sp());
        b.if_stmt(c, &[r1], &[], None, i, sp())
    });
    assert_eq!(if_no_else, (false, false, false, false));

    let if_empty_else = case(|b, i, _n, v, _i2, _name| {
        let c = b.int_const(0, i, sp());
        let a1 = b.int_const(1, i, sp());
        let r1 = b.unary(TirTag::Return, v, a1, sp());
        b.if_stmt(c, &[r1], &[], Some(&[]), i, sp())
    });
    assert_eq!(if_empty_else, (false, false, false, false));

    let if_mid_falls = case(|b, i, _n, v, _i2, _name| {
        let c = b.int_const(0, i, sp());
        let a1 = b.int_const(1, i, sp());
        let r1 = b.unary(TirTag::Return, v, a1, sp());
        let ec1 = b.int_const(2, i, sp());
        let a3 = b.int_const(3, i, sp());
        let er1 = b.unary(TirTag::Return, v, a3, sp());
        let ec2 = b.int_const(4, i, sp());
        let ez = b.int_const(5, i, sp());
        let a6 = b.int_const(6, i, sp());
        let r2 = b.unary(TirTag::Return, v, a6, sp());
        b.if_stmt(
            c,
            &[r1],
            &[(ec1, vec![er1]), (ec2, vec![ez])],
            Some(&[r2]),
            i,
            sp(),
        )
    });
    assert_eq!(if_mid_falls, (false, false, false, false));

    let vd_never = case(|b, i, n, _v, _i2, name| {
        let d = b.unreachable(n, sp());
        var_decl(b, name, false, i, d, sp())
    });
    assert_eq!(vd_never, (true, true, true, true));

    let vd_plain = case(|b, i, _n, _v, _i2, name| {
        let z = b.int_const(0, i, sp());
        var_decl(b, name, false, i, z, sp())
    });
    assert_eq!(vd_plain, (false, false, false, false));

    let as_never = case(|b, i, n, _v, _i2, name| {
        let d = b.unreachable(n, sp());
        assign(b, name, i, d, sp())
    });
    assert_eq!(as_never, (true, true, true, true));

    let ca_never = case(|b, i, n, _v, _i2, name| {
        let d = b.unreachable(n, sp());
        compound_assign(b, name, CompoundOp::Add, i, d, sp())
    });
    assert_eq!(ca_never, (true, true, true, true));

    let brk = case(|b, i, _n, _v, _i2, _name| b.break_stmt(i, sp()));
    assert_eq!(brk, (false, true, false, true));
}

#[test]
fn float_const_and_fadd_round_trip() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], pool.int(), sp());

    // Float operands feed the float ops; integer operands feed
    // the integer ops. The TIR builder doesn't enforce operand
    // shape (sema does), but mirroring real usage keeps the
    // test honest.
    let lit_f1 = b.float_const(1.5, pool.float(), sp());
    let lit_f2 = b.float_const(2.5, pool.float(), sp());
    let lit_i1 = b.int_const(1, pool.int(), sp());
    let lit_i2 = b.int_const(2, pool.int(), sp());

    let fadd = b.binary(TirTag::FAdd, pool.float(), lit_f1, lit_f2, sp());
    let icmp_lt = b.binary(TirTag::ICmpLt, pool.bool_(), lit_i1, lit_i2, sp());
    let imod = b.binary(TirTag::IMod, pool.int(), lit_i1, lit_i2, sp());

    // Result types match the operator category: float arithmetic
    // stays float, ordering produces bool, integer modulo stays int.
    assert_eq!(b.ty_of(fadd), pool.float());
    assert_eq!(b.ty_of(icmp_lt), pool.bool_());
    assert_eq!(b.ty_of(imod), pool.int());
}

#[test]
fn if_stmt_round_trips_through_extra() {
    let mut pool = InternPool::new();
    let bool_ty = pool.bool_();
    let int_ty = pool.int();
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], pool.void(), sp());
    let cond = b.bool_const(true, bool_ty, sp());
    let s1 = b.int_const(1, int_ty, sp());
    let then_ret = b.unary(TirTag::Return, pool.void(), s1, sp());
    let s2 = b.int_const(2, int_ty, sp());
    let else_ret = b.unary(TirTag::Return, pool.void(), s2, sp());

    let if_ref = b.if_stmt(cond, &[then_ret], &[], Some(&[else_ret]), pool.void(), sp());

    let tir = b.finish(&[if_ref]);
    let view = tir.if_stmt_view(if_ref);
    assert_eq!(view.cond, cond);
    assert_eq!(
        view.then_stmts.into_iter().collect::<Vec<_>>(),
        vec![then_ret]
    );
    assert!(view.elif_branches.is_empty());
    assert_eq!(
        view.else_stmts
            .map(|stmts| stmts.into_iter().collect::<Vec<_>>()),
        Some(vec![else_ret])
    );
}

#[test]
fn borrowed_if_view_iterates_all_branches_without_losing_empty_else() {
    let mut pool = InternPool::new();
    let bool_ty = pool.bool_();
    let int_ty = pool.int();
    let void_ty = pool.void();
    let main = pool.intern_str("main");
    let mut b = TirBuilder::new(main, vec![], void_ty, sp());
    let cond = b.bool_const(true, bool_ty, sp());
    let then_stmt = b.int_const(1, int_ty, sp());
    let elif_cond_a = b.bool_const(false, bool_ty, sp());
    let elif_stmt = b.int_const(2, int_ty, sp());
    let elif_cond_b = b.bool_const(true, bool_ty, sp());
    let empty_else_cond = b.bool_const(false, bool_ty, sp());
    let with_empty_else = b.if_stmt(
        cond,
        &[then_stmt],
        &[(elif_cond_a, vec![elif_stmt]), (elif_cond_b, vec![])],
        Some(&[]),
        void_ty,
        sp(),
    );
    let without_else = b.if_stmt(empty_else_cond, &[], &[], None, void_ty, sp());
    let tir = b.finish(&[with_empty_else, without_else]);

    let view = tir.if_stmt_view(with_empty_else);
    assert_eq!(view.cond, cond);
    assert_eq!(
        view.then_stmts.into_iter().collect::<Vec<_>>(),
        vec![then_stmt]
    );
    let elifs: Vec<_> = view
        .elif_branches
        .iter()
        .map(|arm| (arm.cond, arm.body.into_iter().collect::<Vec<_>>()))
        .collect();
    assert_eq!(
        elifs,
        vec![(elif_cond_a, vec![elif_stmt]), (elif_cond_b, vec![])]
    );
    assert_eq!(view.else_stmts.unwrap().len(), 0);

    let view = tir.if_stmt_view(without_else);
    assert!(view.elif_branches.is_empty());
    assert!(view.else_stmts.is_none());
}

#[test]
fn borrowed_loop_views_preserve_headers_and_bodies() {
    let mut pool = InternPool::new();
    let bool_ty = pool.bool_();
    let int_ty = pool.int();
    let void_ty = pool.void();
    let main = pool.intern_str("main");
    let name = pool.intern_str("i");
    let mut b = TirBuilder::new(main, vec![], void_ty, sp());
    let cond = b.bool_const(true, bool_ty, sp());
    let while_stmt = b.int_const(1, int_ty, sp());
    let start = b.int_const(0, int_ty, sp());
    let end = b.int_const(4, int_ty, sp());
    let induction = declare(&mut b, name, int_ty, false);
    let for_stmt = b.int_const(2, int_ty, sp());
    let while_loop = b.while_loop(cond, &[while_stmt], void_ty, sp());
    let for_loop = for_range(&mut b, induction, start, end, &[for_stmt], void_ty, sp());
    let tir = b.finish(&[while_loop, for_loop]);

    let view = tir.while_loop_view(while_loop);
    assert_eq!(view.cond, cond);
    assert_eq!(view.body.into_iter().collect::<Vec<_>>(), vec![while_stmt]);
    let view = tir.for_range_view(for_loop);
    assert_eq!(tir.binding_name(view.id), name);
    assert_eq!(view.start, start);
    assert_eq!(view.end, end);
    assert_eq!(view.body.into_iter().collect::<Vec<_>>(), vec![for_stmt]);
}

#[test]
fn assign_round_trips() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let x = pool.intern_str("x");
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let init = b.int_const(42, int_ty, sp());
    let decl = var_decl(&mut b, x, true, int_ty, init, sp());
    let new_val = b.int_const(99, int_ty, sp());
    let asgn = assign(&mut b, x, int_ty, new_val, sp());
    let zero = b.int_const(0, int_ty, sp());
    let ret = b.unary(TirTag::Return, pool.void(), zero, sp());
    let tir = b.finish(&[decl, asgn, ret]);

    let v = tir.assign_view(asgn);
    assert_eq!(tir.binding_name(v.id), x);
    assert_eq!(v.value, new_val);
    assert_eq!(tir.inst(asgn).ty, int_ty);
}

#[test]
fn compound_assign_round_trips() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let x = pool.intern_str("x");
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], int_ty, sp());
    let init = b.int_const(10, int_ty, sp());
    let decl = var_decl(&mut b, x, true, int_ty, init, sp());
    let delta = b.int_const(5, int_ty, sp());
    let ca = compound_assign(&mut b, x, CompoundOp::Add, int_ty, delta, sp());
    let zero = b.int_const(0, int_ty, sp());
    let ret = b.unary(TirTag::Return, pool.void(), zero, sp());
    let tir = b.finish(&[decl, ca, ret]);

    let v = tir.compound_assign_view(ca);
    assert_eq!(tir.binding_name(v.id), x);
    assert_eq!(v.op, CompoundOp::Add);
    assert_eq!(v.value, delta);
    assert_eq!(tir.inst(ca).ty, int_ty);
}

#[test]
fn unreachable_inst_carries_error_type() {
    let mut pool = InternPool::new();
    let err_ty = pool.error_type();
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], pool.int(), sp());
    let u = b.unreachable(err_ty, sp());
    let tir = b.finish(&[u]);
    assert!(matches!(tir.inst(u).tag, TirTag::Unreachable));
    assert_eq!(tir.inst(u).ty, err_ty);
}

#[test]
fn slice_and_to_view_round_trip_and_dump() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let view_ty = pool.str_view();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");

    let mut b = TirBuilder::new(main, vec![], pool.void(), sp());
    let base = var(&mut b, s, str_ty, sp());
    let lo = b.int_const(0, pool.int(), sp());
    // `s[0:]` — end omitted, exercising the `None` bound.
    let slice = b.slice(base, Some(lo), None, view_ty, sp());
    // `str → strview` conversion of the same variable — a fresh
    // read: each use of a binding emits its own `Var` instruction,
    // so the body stays tree-shaped.
    let base2 = var(&mut b, s, str_ty, sp());
    let view = b.to_view(base2, view_ty, sp());
    let tir = b.finish(&[slice, view]);

    assert_eq!(tir.inst(slice).ty, view_ty);
    match tir.inst(slice).data {
        TirData::Slice {
            base: bb,
            start,
            end,
        } => {
            assert_eq!(bb, base);
            assert_eq!(start, Some(lo));
            assert_eq!(end, None);
        }
        other => panic!("expected TirData::Slice, got {:?}", other),
    }
    assert!(matches!(tir.inst(view).tag, TirTag::ToView));
    assert_eq!(tir.inst(view).ty, view_ty);

    let out = format!("{}", dump(std::slice::from_ref(&tir), &pool));
    assert!(out.contains("= slice %1, %2.._"), "got:\n{}", out);
    assert!(out.contains("= to_view %4"), "got:\n{}", out);
}

#[test]
fn destructure_round_trips_and_owner_tokens() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let str_ty = pool.str_();
    let main = pool.intern_str("main");
    let q = pool.intern_str("q");
    let s = pool.intern_str("s");
    let pair_ty = pool.anon_struct(&[(q, int_ty), (s, str_ty)]);

    let mut b = TirBuilder::new(main, vec![], pool.void(), sp());
    // A struct-typed value: simulate the call result with a Var read
    // (the builder does not enforce producer shapes).
    let rhs = var(&mut b, main, pair_ty, sp());
    // Owner tokens: one FieldAccess per BOUND field, immediately before
    // the Destructure, plan order (field 1 is a wildcard here).
    let owner0 = b.field_access(rhs, 0, int_ty, sp());
    let destr = destructure(
        &mut b,
        rhs,
        &[(0, Some(q), int_ty), (1, None, str_ty)],
        sp(),
    );
    assert_eq!(owner0.index(), destr.index() - 1);
    let tir = b.finish(&[destr]);

    assert_eq!(tir.inst(destr).tag, TirTag::Destructure);
    assert_eq!(tir.inst(destr).ty, pair_ty);
    let view = tir.destructure_view(destr);
    assert_eq!(view.rhs, rhs);
    assert_eq!(view.fields.len(), 2);
    assert_eq!(view.fields[0].field_index, 0);
    assert_eq!(view.fields[0].bind.map(|id| tir.binding_name(id)), Some(q));
    assert_eq!(view.fields[0].ty, int_ty);
    assert_eq!(view.fields[1].field_index, 1);
    assert_eq!(view.fields[1].bind, None);
    assert_eq!(view.fields[1].ty, str_ty);

    // The +1 bind encoding must preserve BindingId 0 as distinct from a wildcard.
    let derive = pool.intern_str("derive");
    let mut b = TirBuilder::new(main, vec![], pool.void(), sp());
    let rhs = b.int_const(0, pair_ty, sp());
    let _owner0 = b.field_access(rhs, 0, int_ty, sp());
    let _owner1 = b.field_access(rhs, 1, str_ty, sp());
    let destr = destructure(
        &mut b,
        rhs,
        &[(0, Some(derive), int_ty), (1, Some(q), str_ty)],
        sp(),
    );
    let tir = b.finish(&[destr]);
    let view = tir.destructure_view(destr);
    assert_eq!(view.fields[0].bind, Some(BindingId::from_index(0)));
    assert_eq!(
        view.fields[0].bind.map(|id| tir.binding_name(id)),
        Some(derive)
    );
    assert_eq!(view.fields[1].bind.map(|id| tir.binding_name(id)), Some(q));

    let owners = tir.destructure_bound_owner_refs(destr);
    assert_eq!(owners.len(), 2);
}

#[test]
fn enum_lit_round_trips_through_extra() {
    let mut pool = InternPool::new();
    let shape = pool.intern_str("Shape");
    let enum_ty = pool.declare_enum(crate::declaration::DeclId::synthetic(0), shape);
    let float_ty = pool.float();

    let mut b = TirBuilder::new(shape, vec![], pool.void(), sp());
    let w = b.float_const(3.0, float_ty, sp());
    let h = b.float_const(4.0, float_ty, sp());
    let lit = b.enum_lit(enum_ty, 1, false, &[(0, w), (1, h)], sp());
    let tir = b.finish(&[lit]);

    let view = tir.enum_lit_view(lit);
    assert_eq!(view.ty, enum_ty);
    assert_eq!(view.variant_index, 1);
    assert!(!view.positional);
    assert_eq!(view.fields().collect::<Vec<_>>(), vec![(0, w), (1, h)]);
    assert_eq!(tir.inst(lit).ty, enum_ty);

    // Wire layout is pinned: [TY, VARIANT, ARGC, FLAGS, (FIELD_IDX, REF) x ARGC].
    let inst = tir.inst(lit);
    let TirData::Extra(rng) = inst.data else {
        panic!("expected TirData::Extra, got {:?}", inst.data);
    };
    let slice = &tir.extra[rng.as_range()];
    assert_eq!(slice[0], enum_ty.raw());
    assert_eq!(slice[1], 1);
    assert_eq!(slice[2], 2);
    assert_eq!(slice[3], 0);
    assert_eq!(slice[4], 0);
    assert_eq!(slice[5], w.raw());
    assert_eq!(slice[6], 1);
    assert_eq!(slice[7], h.raw());
}

#[test]
fn enum_lit_positional_flag_round_trips() {
    let mut pool = InternPool::new();
    let shape = pool.intern_str("Shape");
    let enum_ty = pool.declare_enum(crate::declaration::DeclId::synthetic(0), shape);
    let float_ty = pool.float();

    let mut b = TirBuilder::new(shape, vec![], pool.void(), sp());
    let v = b.float_const(5.0, float_ty, sp());
    let lit = b.enum_lit(enum_ty, 0, true, &[(0, v)], sp());
    let tir = b.finish(&[lit]);

    let view = tir.enum_lit_view(lit);
    assert!(view.positional, "parenthesized form sets the flag");
    assert_eq!(view.fields().collect::<Vec<_>>(), vec![(0, v)]);
}

#[test]
fn enum_lit_unit_variant_round_trips_empty_args() {
    let mut pool = InternPool::new();
    let shape = pool.intern_str("Shape");
    let enum_ty = pool.declare_enum(crate::declaration::DeclId::synthetic(0), shape);

    let mut b = TirBuilder::new(shape, vec![], pool.void(), sp());
    let lit = b.enum_lit(enum_ty, 0, false, &[], sp());
    let tir = b.finish(&[lit]);

    let view = tir.enum_lit_view(lit);
    assert_eq!(view.ty, enum_ty);
    assert_eq!(view.variant_index, 0);
    assert!(!view.positional);
    assert_eq!(view.fields().count(), 0);
}

#[test]
fn walk_operands_visits_enum_lit_fields_and_enum_eq_ne_operands() {
    let mut pool = InternPool::new();
    let shape = pool.intern_str("Shape");
    let enum_ty = pool.declare_enum(crate::declaration::DeclId::synthetic(0), shape);
    let float_ty = pool.float();

    let mut b = TirBuilder::new(shape, vec![], pool.void(), sp());
    let w = b.float_const(3.0, float_ty, sp());
    let h = b.float_const(4.0, float_ty, sp());
    let lit = b.enum_lit(enum_ty, 1, false, &[(0, w), (1, h)], sp());
    // Fresh refs per comparison: the body is tree-shaped, so no
    // instruction may feed two parents.
    let a = b.enum_lit(enum_ty, 0, false, &[], sp());
    let c = b.enum_lit(enum_ty, 0, false, &[], sp());
    let eq = b.binary(TirTag::EnumEq, pool.bool_(), a, c, sp());
    let d = b.enum_lit(enum_ty, 1, false, &[], sp());
    let e = b.enum_lit(enum_ty, 1, false, &[], sp());
    let ne = b.binary(TirTag::EnumNe, pool.bool_(), d, e, sp());
    let tir = b.finish(&[lit, eq, ne]);

    let mut operands = Vec::new();
    tir.walk_operands(lit, &mut |_parent, child, kind| {
        assert!(matches!(kind, ChildKind::Operand));
        operands.push(child);
    });
    assert_eq!(operands, vec![w, h]);

    let mut operands = Vec::new();
    tir.walk_operands(eq, &mut |_parent, child, kind| {
        assert!(matches!(kind, ChildKind::Operand));
        operands.push(child);
    });
    assert_eq!(operands, vec![a, c]);

    let mut operands = Vec::new();
    tir.walk_operands(ne, &mut |_parent, child, kind| {
        assert!(matches!(kind, ChildKind::Operand));
        operands.push(child);
    });
    assert_eq!(operands, vec![d, e]);
}

#[test]
fn walk_operands_visits_if_and_loop_payloads_in_order() {
    let mut pool = InternPool::new();
    let name = pool.intern_str("main");
    let int_ty = pool.int();
    let void_ty = pool.void();
    let mut b = TirBuilder::new(name, vec![], void_ty, sp());
    let refs: Vec<_> = (0..12)
        .map(|value| b.int_const(value, int_ty, sp()))
        .collect();
    let [
        cond,
        then_a,
        then_b,
        elif_cond,
        elif_stmt,
        else_stmt,
        while_cond,
        while_a,
        while_b,
        start,
        end,
        for_stmt,
    ] = refs[..]
    else {
        unreachable!()
    };

    let if_stmt = b.if_stmt(
        cond,
        &[then_a, then_b],
        &[(elif_cond, vec![elif_stmt])],
        Some(&[else_stmt]),
        void_ty,
        sp(),
    );
    let while_loop = b.while_loop(while_cond, &[while_a, while_b], void_ty, sp());
    let induction = declare(&mut b, name, int_ty, false);
    let for_loop = for_range(&mut b, induction, start, end, &[for_stmt], void_ty, sp());
    let tir = b.finish(&[if_stmt, while_loop, for_loop]);

    assert_eq!(
        tir.loop_body_view(while_loop)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        vec![while_a, while_b]
    );
    assert_eq!(
        tir.loop_body_view(for_loop)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        vec![for_stmt]
    );

    let mut edges = Vec::new();
    tir.walk_operands(if_stmt, &mut |_parent, child, kind| {
        edges.push((child, kind))
    });
    assert_eq!(
        edges,
        vec![
            (cond, ChildKind::Operand),
            (then_a, ChildKind::BodyStmt),
            (then_b, ChildKind::BodyStmt),
            (elif_cond, ChildKind::Operand),
            (elif_stmt, ChildKind::BodyStmt),
            (else_stmt, ChildKind::BodyStmt),
        ]
    );

    edges.clear();
    tir.walk_operands(while_loop, &mut |_parent, child, kind| {
        edges.push((child, kind))
    });
    assert_eq!(
        edges,
        vec![
            (while_cond, ChildKind::Operand),
            (while_a, ChildKind::BodyStmt),
            (while_b, ChildKind::BodyStmt),
        ]
    );

    edges.clear();
    tir.walk_operands(for_loop, &mut |_parent, child, kind| {
        edges.push((child, kind))
    });
    assert_eq!(
        edges,
        vec![
            (start, ChildKind::Operand),
            (end, ChildKind::Operand),
            (for_stmt, ChildKind::BodyStmt),
        ]
    );
}

#[test]
fn collect_jump_path_iter_stops_after_the_target() {
    let mut pool = InternPool::new();
    let name = pool.intern_str("main");
    let int_ty = pool.int();
    let void_ty = pool.void();
    let mut b = TirBuilder::new(name, vec![], void_ty, sp());
    let before = b.int_const(1, int_ty, sp());
    let target = b.int_const(2, int_ty, sp());
    let after = b.int_const(3, int_ty, sp());
    let tir = b.finish(&[before, target, after]);

    let mut path = std::collections::HashSet::new();
    assert!(tir.collect_jump_path_iter([before, target, after], target, &mut path));
    assert!(path.contains(&before));
    assert!(path.contains(&target));
    assert!(!path.contains(&after));
}

#[test]
fn collect_jump_path_iter_borrows_nested_loop_bodies() {
    let mut pool = InternPool::new();
    let name = pool.intern_str("main");
    let loop_var = pool.intern_str("i");
    let int_ty = pool.int();
    let bool_ty = pool.bool_();
    let void_ty = pool.void();
    let mut b = TirBuilder::new(name, vec![], void_ty, sp());

    let cond = b.bool_const(true, bool_ty, sp());
    let while_before = b.int_const(1, int_ty, sp());
    let while_target = b.int_const(2, int_ty, sp());
    let while_after = b.int_const(3, int_ty, sp());
    let while_loop = b.while_loop(
        cond,
        &[while_before, while_target, while_after],
        void_ty,
        sp(),
    );

    let start = b.int_const(0, int_ty, sp());
    let end = b.int_const(4, int_ty, sp());
    let induction = declare(&mut b, loop_var, int_ty, false);
    let for_before = b.int_const(5, int_ty, sp());
    let for_target = b.int_const(6, int_ty, sp());
    let for_after = b.int_const(7, int_ty, sp());
    let for_loop = for_range(
        &mut b,
        induction,
        start,
        end,
        &[for_before, for_target, for_after],
        void_ty,
        sp(),
    );
    let tir = b.finish(&[while_loop, for_loop]);

    let mut path = std::collections::HashSet::new();
    assert!(tir.collect_jump_path_iter([while_loop], while_target, &mut path));
    for reachable in [while_loop, cond, while_before, while_target] {
        assert!(path.contains(&reachable));
    }
    assert!(!path.contains(&while_after));

    path.clear();
    assert!(tir.collect_jump_path_iter([for_loop], for_target, &mut path));
    for reachable in [for_loop, start, end, for_before, for_target] {
        assert!(path.contains(&reachable));
    }
    assert!(!path.contains(&for_after));
}

#[test]
fn destructure_dump_lists_fields() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let q = pool.intern_str("q");
    let pair_ty = pool.anon_struct(&[(q, int_ty)]);

    let mut b = TirBuilder::new(main, vec![], pool.void(), sp());
    let rhs = var(&mut b, main, pair_ty, sp());
    let owner = b.field_access(rhs, 0, int_ty, sp());
    let _ = owner;
    let destr = destructure(&mut b, rhs, &[(0, Some(q), int_ty)], sp());
    let tir = b.finish(&[destr]);

    let out = format!("{}", dump(std::slice::from_ref(&tir), &pool));
    assert!(
        out.contains("= destructure %1 {0: q: int}"),
        "got:\n{}",
        out
    );
}

#[test]
fn enum_lit_dump_lists_variant_and_fields() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let shape = pool.intern_str("Shape");
    let pair = pool.intern_str("Pair");
    let enum_ty = pool.declare_enum(crate::declaration::DeclId::synthetic(0), shape);
    pool.define_enum(
        enum_ty,
        shape,
        &[EnumVariantDef {
            name: pair,
            kind: VariantKind::Tuple,
            fields: vec![(pair, int_ty), (pair, int_ty)],
        }],
        StructFlags::default(),
    );
    let main = pool.intern_str("main");

    let mut b = TirBuilder::new(main, vec![], pool.void(), sp());
    let w = b.int_const(3, int_ty, sp());
    let h = b.int_const(4, int_ty, sp());
    let lit = b.enum_lit(enum_ty, 0, false, &[(0, w), (1, h)], sp());
    let tir = b.finish(&[lit]);

    let out = format!("{}", dump(std::slice::from_ref(&tir), &pool));
    assert!(
        out.contains("= enum_lit Shape variant=0 {0: %1, 1: %2}"),
        "got:\n{out}"
    );
    assert!(!out.contains("<malformed"), "got:\n{out}");
}

#[test]
fn require_bindings_rejects_mismatched_param_and_decl_kinds() {
    let mut pool = InternPool::new();
    let int_ty = pool.int();
    let main = pool.intern_str("main");
    let x = pool.intern_str("x");
    let y = pool.intern_str("y");

    let mut bad_param = TirBuilder::new(main, vec![], pool.void(), sp());
    let local_id = bad_param.register_binding(BindingInfo::new(
        x,
        int_ty,
        BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ScopeId::from_index(0),
        sp(),
    ));
    bad_param.push_param(TirParam::new(local_id, x, int_ty, ParamMode::Borrow, sp()));
    let bad_param_tir = bad_param.finish(&[]);
    let err = bad_param_tir
        .require_bindings()
        .expect_err("parameter pointing at local binding kind must fail");
    assert!(err.contains("parameter binding"), "{err}");

    let mut bad_decl = TirBuilder::new(main, vec![], pool.void(), sp());
    let temp_id = bad_decl.register_binding(BindingInfo::new(
        y,
        int_ty,
        BindingKind::Temporary,
        ScopeId::from_index(0),
        sp(),
    ));
    let one = bad_decl.int_const(1, int_ty, sp());
    let decl = bad_decl.var_decl(temp_id, false, int_ty, one, sp());
    let bad_decl_tir = bad_decl.finish(&[decl]);
    let err = bad_decl_tir
        .require_bindings()
        .expect_err("var_decl pointing at temporary binding kind must fail");
    assert!(err.contains("local declaration binding"), "{err}");
}

#[test]
fn fallible_literal_views_reject_invalid_references_and_tags() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let field = pool.intern_str("value");
    let struct_ty = pool.anon_struct(&[(field, pool.int())]);
    let mut builder = TirBuilder::new(main, vec![], struct_ty, sp());
    let value = builder.int_const(1, pool.int(), sp());
    let literal = builder.struct_lit(struct_ty, &[(0, value)], sp());
    let mut tir = builder.finish(&[literal]);

    assert!(tir.try_enum_lit_view(literal).is_none());
    assert!(tir.try_struct_lit_view(TirRef::param(0)).is_none());
    let range = match tir.inst(literal).data {
        TirData::Extra(range) => range,
        _ => unreachable!(),
    };
    tir.extra[range.offset as usize + 3] = 0;
    assert!(tir.try_struct_lit_view(literal).is_none());

    let enum_name = pool.intern_str("Choice");
    let enum_ty = pool.declare_enum(crate::declaration::DeclId::synthetic(40), enum_name);
    let variant_name = pool.intern_str("A");
    pool.define_enum(
        enum_ty,
        enum_name,
        &[EnumVariantDef {
            name: variant_name,
            kind: VariantKind::Tuple,
            fields: vec![(field, pool.int())],
        }],
        StructFlags::default(),
    );
    let mut builder = TirBuilder::new(main, vec![], enum_ty, sp());
    let value = builder.int_const(1, pool.int(), sp());
    let literal = builder.enum_lit(enum_ty, 0, false, &[(0, value)], sp());
    let mut tir = builder.finish(&[literal]);
    let range = match tir.inst(literal).data {
        TirData::Extra(range) => range,
        _ => unreachable!(),
    };
    tir.extra[range.offset as usize + 5] = 0;
    assert!(tir.try_enum_lit_view(literal).is_none());
}

#[test]
fn require_bindings_rejects_malformed_destructure_plan() {
    let mut pool = InternPool::new();
    let int = pool.int();
    let main = pool.intern_str("main");
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let third = pool.intern_str("third");
    let struct_ty = pool.anon_struct(&[(first, int), (second, int), (third, int)]);
    let span = Span::EMPTY;
    let mut builder = TirBuilder::new(main, vec![], pool.void(), span);
    let first_value = builder.int_const(1, int, span);
    let second_value = builder.int_const(2, int, span);
    let third_value = builder.int_const(3, int, span);
    let rhs = builder.struct_lit(
        struct_ty,
        &[(0, first_value), (1, second_value), (2, third_value)],
        span,
    );
    let plan = builder.destructure(
        rhs,
        &[
            (0, None, int),
            (1, None, int),
            (2, Some(BindingId::from_index(99)), int),
        ],
        span,
    );
    let mut tir = builder.finish(&[plan]);
    let TirData::Extra(range) = tir.instructions[plan.index()].data else {
        unreachable!()
    };
    tir.extra[range.offset as usize + 8] = 0;

    let error = tir
        .require_bindings()
        .expect_err("malformed plan must fail");
    assert!(error.contains("destructure"), "{error}");
    assert!(error.contains(&plan.raw().to_string()), "{error}");
}
