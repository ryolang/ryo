use super::preparation::SemaPreparation;
use super::tests::*;
use super::*;
use ryo_core::tir::TirTag;
use ryo_core::types::TypeKind;

fn assert_final_type(tirs: &[Tir], pool: &InternPool, name: &str, expected: &str) -> TypeId {
    let return_type = tir_named(tirs, pool, name).return_type;
    assert_eq!(pool.kind(return_type), TypeKind::ErrorUnion, "{name}");
    assert_eq!(pool.display(return_type).to_string(), expected, "{name}");
    return_type
}

fn assert_no_placeholders(tirs: &[Tir], pool: &InternPool) {
    for tir in tirs {
        assert_ne!(pool.kind(tir.return_type), TypeKind::InferredErrorUnion);
        for inst in tir.instructions.iter().skip(1) {
            assert_ne!(
                pool.kind(inst.ty),
                TypeKind::InferredErrorUnion,
                "unresolved placeholder in {}",
                pool.str(tir.name)
            );
        }
    }
}

fn assert_coercions_patched(tirs: &[Tir], pool: &InternPool, name: &str) {
    let tir = tir_named(tirs, pool, name);
    let coercions: Vec<_> = tir
        .instructions
        .iter()
        .filter(|inst| inst.tag == TirTag::ErrorUnionCoerce)
        .collect();
    assert!(
        !coercions.is_empty(),
        "expected deferred coercions in {name}"
    );
    for coercion in coercions {
        assert_eq!(coercion.ty, tir.return_type, "unpatched coercion in {name}");
    }
}

fn assert_inferred_cycle_rejected(src: &str) {
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(
        count_code(&diags, DiagCode::CycleInResolution),
        1,
        "expected one cycle diagnostic: {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|diag| diag.message.contains("explicit error union")),
        "diagnostic must recommend explicit unions: {diags:?}"
    );
    assert_eq!(diags.len(), 1, "unexpected cascading errors: {diags:?}");
}

#[test]
fn direct_error_returns_form_a_concrete_union() {
    let src = r#"error A
error B
fn choose(which: int) -> !str:
	if which == 1:
		return A
	if which == 2:
		return B
	return "ok"
"#;
    let (tirs, context) = run(src).expect("direct errors should infer");
    let pool = context.pool();
    let return_type = assert_final_type(&tirs, pool, "choose", "(A | B)!str");
    assert_eq!(
        pool.error_set_view(pool.error_union_view(return_type).error_set)
            .members
            .len(),
        2
    );
    assert_coercions_patched(&tirs, pool, "choose");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn returned_concrete_union_contributes_all_members() {
    let src = r#"error A
error B
fn concrete() -> (A | B)!str:
	panic("stop")
fn inferred() -> !str:
	return concrete()
"#;
    let (tirs, context) = run(src).expect("returned union should infer");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "inferred", "(A | B)!str");
    assert_coercions_patched(&tirs, pool, "inferred");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn try_propagates_inferred_dependencies_and_patches_early_return() {
    let src = r#"error A
fn inner() -> !str:
	return A
fn outer() -> !str:
	value = try inner()
	return value
"#;
    let (tirs, context) = run(src).expect("try should infer its dependency");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "inner", "A!str");
    assert_final_type(&tirs, pool, "outer", "A!str");
    assert_coercions_patched(&tirs, pool, "outer");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn forward_call_finalizes_callee_before_caller_signature_is_cloned() {
    let src = r#"error A
fn outer() -> !str:
	return inner()
fn inner() -> !str:
	return A
"#;
    let (tirs, context) = run(src).expect("forward inference should resolve");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "outer", "A!str");
    assert_final_type(&tirs, pool, "inner", "A!str");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn explicit_caller_reads_finalized_inferred_signature() {
    let src = r#"error A
fn caller() -> A!int:
	return inner()
fn inner() -> !int:
	return A
"#;
    let (tirs, context) = run(src).expect("explicit caller should wait for inference");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "caller", "A!int");
    assert_final_type(&tirs, pool, "inner", "A!int");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn inference_resolves_chains() {
    let src = r#"error A
fn first() -> !str:
	return A
fn second() -> !str:
	return first()
fn third() -> !str:
	return second()
"#;
    let (tirs, context) = run(src).expect("inference chain should resolve");
    let pool = context.pool();
    for name in ["first", "second", "third"] {
        assert_final_type(&tirs, pool, name, "A!str");
    }
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn inference_reuses_completed_diamond_dependencies() {
    let src = r#"error A
fn leaf() -> !str:
	return A
fn left() -> !str:
	return leaf()
fn right() -> !str:
	return leaf()
fn join(use_left: bool) -> !str:
	if use_left:
		return left()
	return right()
"#;
    let (tirs, context) = run(src).expect("diamond inference should resolve");
    let pool = context.pool();
    for name in ["leaf", "left", "right", "join"] {
        assert_final_type(&tirs, pool, name, "A!str");
    }
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn direct_inferred_recursion_requires_an_explicit_union() {
    assert_inferred_cycle_rejected(
        "fn recurse(n: int) -> !int:\n\tif n == 0:\n\t\treturn 0\n\treturn recurse(n - 1)\n",
    );
}

#[test]
fn mutual_inferred_recursion_requires_explicit_unions() {
    assert_inferred_cycle_rejected(
        "fn a() -> !int:\n\treturn b()\n\nfn b() -> !int:\n\treturn a()\n",
    );
}

#[test]
fn failed_inferred_component_preserves_caller_recovery() {
    fn assert_recovery(src: &str) {
        let (uir, mut pool, astgen_diags) = lower(src);
        assert!(astgen_diags.is_empty(), "got {astgen_diags:?}");
        let mut sink = DiagSink::new();
        let mut context = CompilationContext::new();
        let sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            src,
            Path::new("<test>"),
            &mut context,
        );
        let mut sema = sema.prepare().expect("preparation");
        sema.drive();

        for name in ["a", "b"] {
            let name_id = sema.pool.find_str(name).expect("SCC member name");
            let decl = sema.name_to_decl[&name_id];
            let unit = sema.units().get(decl);
            assert_eq!(unit.state(), DeclState::Failed, "{name}");
            assert!(unit.result().is_none(), "{name}");
            assert!(
                unit.inference()
                    .expect("inferred component must have inference state")
                    .final_union
                    .is_none(),
                "{name}"
            );
        }

        for name in ["explicit", "main"] {
            let name_id = sema.pool.find_str(name).expect("caller name");
            let decl = sema.name_to_decl[&name_id];
            let unit = sema.units().get(decl);
            assert_eq!(unit.state(), DeclState::Resolved, "{name}");
            let tir = unit
                .result()
                .unwrap_or_else(|| panic!("{name} recovery TIR"));
            assert!(
                tir.instructions
                    .iter()
                    .any(|inst| inst.tag == TirTag::Unreachable),
                "{name} should retain diagnostic-only recovery TIR"
            );
        }
        drop(sema);
        let diags = sink.into_diags();
        assert_eq!(diags.len(), 1, "unexpected cascading errors: {diags:?}");
        assert_eq!(count_code(&diags, DiagCode::CycleInResolution), 1);
    }

    assert_recovery(
        "fn a() -> !int:\n\treturn b()\n\nfn b() -> !int:\n\treturn explicit()\n\nfn explicit() -> int:\n\treturn a()\n\nfn main():\n\tx = a()\n\ty = explicit()\n",
    );
    assert_recovery(
        "fn explicit() -> int:\n\treturn a()\n\nfn b() -> !int:\n\treturn explicit()\n\nfn a() -> !int:\n\treturn b()\n\nfn main():\n\tx = b()\n\ty = explicit()\n",
    );
}

#[test]
fn body_analysis_never_enters_a_second_declaration() {
    const BODY_COUNT: usize = 128;
    let mut src = String::from("error A\n");
    for index in (0..BODY_COUNT).rev() {
        if index == 0 {
            src.push_str("fn f0() -> !int:\n\treturn A\n");
        } else {
            src.push_str(&format!(
                "fn f{index}() -> !int:\n\treturn f{}()\n",
                index - 1
            ));
        }
    }

    let (tirs, context) = run(&src).expect("deep inferred chain should resolve iteratively");
    let pool = context.pool();
    assert_eq!(
        tirs.iter()
            .filter(|tir| pool.str(tir.name).starts_with('f'))
            .count(),
        BODY_COUNT
    );
    assert_final_type(&tirs, pool, "f0", "A!int");
    assert_final_type(&tirs, pool, "f127", "A!int");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn mixed_explicit_and_inferred_cycle_gets_targeted_diagnostic() {
    assert_inferred_cycle_rejected(
        "fn a() -> !int:\n\treturn b()\n\nfn b() -> int:\n\treturn a()\n",
    );
}

#[test]
fn explicit_error_union_recursion_remains_legal() {
    let src = r#"error A
fn recurse(n: int) -> A!int:
	if n == 0:
		return 0
	return recurse(n - 1)
"#;
    let (tirs, context) = run(src).expect("explicit-only recursion should remain legal");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "recurse", "A!int");
}

#[test]
fn empty_inferred_set_has_only_a_constructible_success_alternative() {
    let src = "fn succeed() -> !int:\n\treturn 7\n";
    let (tirs, context) = run(src).expect("empty inferred set should be accepted");
    let pool = context.pool();
    let return_type = assert_final_type(&tirs, pool, "succeed", "!int");
    let view = pool.error_union_view(return_type);
    assert_eq!(view.success, pool.int());
    assert!(pool.error_set_view(view.error_set).members.is_empty());
    assert!(pool.enum_view(view.error_set).is_empty());
    let variants: Vec<_> = pool.enum_view(return_type).variants().collect();
    assert_eq!(pool.str(variants[0].name), "Ok");
    assert_eq!(variants[0].fields[0].ty, pool.int());
    assert_eq!(pool.str(variants[1].name), "Err");
    assert!(pool.enum_view(variants[1].fields[0].ty).is_empty());
    assert_coercions_patched(&tirs, pool, "succeed");
}

#[test]
fn qualified_error_inference_from_one_member_stays_narrow() {
    let src = r#"errors IoError:
	Eof
	ReadFailed(str)
	InvalidUtf8(code: int, message: str)
fn read() -> !str:
	return IoError.Eof
"#;
    let (tirs, context) = run(src).expect("one returned member should infer");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "read", "IoError.Eof!str");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn qualified_error_inference_from_alias_contributes_every_member() {
    let src = r#"errors IoError:
	Eof
	ReadFailed(str)
	InvalidUtf8(code: int, message: str)
fn forward(value: IoError) -> !str:
	return value
"#;
    let (tirs, context) = run(src).expect("a broad alias value should infer all members");
    let pool = context.pool();
    assert_final_type(
        &tirs,
        pool,
        "forward",
        "(IoError.Eof | IoError.ReadFailed | IoError.InvalidUtf8)!str",
    );
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn inferred_dependencies_include_unresolved_call_candidates() {
    let src = r#"error A
fn outer() -> !int:
	return Inner()
fn Inner() -> !int:
	return A
"#;
    let (tirs, context) = run(src).expect("uppercase inferred call should schedule its callee");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "outer", "A!int");
    assert_final_type(&tirs, pool, "Inner", "A!int");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn utf8_constructor_does_not_create_inferred_call_edge() {
    let src = r#"fn Utf8Error() -> !int:
	return other()
fn other() -> !int:
	return Utf8Error("bad")
fn main():
	return
"#;
    let (tirs, context) = run(src).expect("constructor must not close a call cycle");
    let pool = context.pool();
    assert_final_type(&tirs, pool, "Utf8Error", "Utf8Error!int");
    assert_final_type(&tirs, pool, "other", "Utf8Error!int");
    assert_no_placeholders(&tirs, pool);
}

#[test]
fn lowercase_named_candidate_calls_build_the_same_inferred_graph() {
    let mut pool = InternPool::new();
    let first = pool.intern_str("first");
    let second = pool.intern_str("second");
    let int = pool.intern_str("int");
    let mut builder = ryo_core::uir::UirBuilder::new();
    let value = builder.int_literal(1, Span::EMPTY);
    let call = builder.error_construct(
        second,
        None,
        None,
        ryo_core::uir::UirVariantForm {
            positional: false,
            named_parens: true,
            mixed_fields: false,
            recovery: ryo_core::uir::UirCandidateRecovery::UnqualifiedName,
        },
        &[(0, value)],
        Span::EMPTY,
    );
    let statement = builder.unary(InstTag::ExprStmt, call, Span::EMPTY);
    let return_type = builder.type_name(int, false, Span::EMPTY);
    builder.add_function(first, vec![], Some(return_type), &[statement], Span::EMPTY);
    builder.add_function(second, vec![], Some(return_type), &[], Span::EMPTY);
    let uir = builder.finish().with_layout_context(&pool);
    let mut sink = DiagSink::new();
    let mut context = CompilationContext::new();
    let sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        std::path::Path::new("<test>"),
        &mut context,
    );
    let sema = sema.prepare().expect("preparation");
    assert_eq!(
        super::error_inference::direct_named_call_graph(&sema),
        [vec![1], vec![]]
    );
}

#[test]
fn invalid_direct_recovery_states_do_not_create_call_edges() {
    for recovery in [
        ryo_core::uir::UirCandidateRecovery::MethodCall,
        ryo_core::uir::UirCandidateRecovery::RejectedSyntax,
    ] {
        let mut pool = InternPool::new();
        let first = pool.intern_str("first");
        let second = pool.intern_str("second");
        let int = pool.intern_str("int");
        let mut builder = ryo_core::uir::UirBuilder::new();
        let value = builder.int_literal(1, Span::EMPTY);
        let call = builder.error_construct(
            second,
            None,
            None,
            ryo_core::uir::UirVariantForm {
                positional: true,
                named_parens: false,
                mixed_fields: false,
                recovery,
            },
            &[(0, value)],
            Span::EMPTY,
        );
        let statement = builder.unary(InstTag::ExprStmt, call, Span::EMPTY);
        let return_type = builder.type_name(int, false, Span::EMPTY);
        builder.add_function(first, vec![], Some(return_type), &[statement], Span::EMPTY);
        builder.add_function(second, vec![], Some(return_type), &[], Span::EMPTY);
        let uir = builder.finish().with_layout_context(&pool);
        let mut sink = DiagSink::new();
        let mut context = CompilationContext::new();
        let sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            std::path::Path::new("<test>"),
            &mut context,
        );
        let sema = sema.prepare().expect("preparation");
        assert_eq!(
            super::error_inference::direct_named_call_graph(&sema),
            [Vec::<u32>::new(), Vec::<u32>::new()],
            "unexpected edge for {recovery:?}"
        );
    }
}

#[test]
fn inference_rejects_conflicting_family_revisions() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let mut sink = DiagSink::new();
    let a_name = pool.intern_str("A");
    let b_name = pool.intern_str("B");
    let a = pool.declare_error(DeclId::synthetic(10), a_name);
    let b = pool.declare_error(DeclId::synthetic(11), b_name);
    pool.define_error(
        a,
        ryo_core::types::EnumVariantDef {
            name: a_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    pool.define_error(
        b,
        ryo_core::types::EnumVariantDef {
            name: b_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let family = DeclId::synthetic(20);
    let first = pool.error_family(family, &[a]);
    let second = pool.error_family(family, &[b]);
    let mut builder = ryo_core::uir::UirBuilder::new();
    let success = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
    let inferred = builder.type_error_union(&[], success, true, Span::EMPTY);
    builder.add_function(
        pool.intern_str("f"),
        vec![],
        Some(inferred),
        &[],
        Span::EMPTY,
    );
    let uir = builder.finish().with_layout_context(&pool);
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        std::path::Path::new("test.ryo"),
        &mut context,
    )
    .prepare()
    .expect("preparation");
    let decl = sema.declaration_ids.functions[0];
    sema.units_mut().get_mut(decl).initialize_inference();

    super::error_inference::record_error_set(&mut sema, decl, first);
    super::error_inference::record_error_set(&mut sema, decl, second);

    assert!(sema.sink.has_errors());
    assert_eq!(sema.units().get(decl).state(), DeclState::Failed);
    assert!(
        sema.units()
            .get(decl)
            .inference()
            .expect("inference state")
            .final_union
            .is_none()
    );

    sema.resolve_decl(decl);
    assert_eq!(sema.units().get(decl).state(), DeclState::Failed);
    assert!(sema.units().get(decl).result().is_none());
    assert!(
        sema.units()
            .get(decl)
            .inference()
            .expect("inference state")
            .final_union
            .is_none()
    );
}

#[test]
fn dependency_merge_failure_preserves_failed_inference() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let mut sink = DiagSink::new();
    let a_name = pool.intern_str("A");
    let b_name = pool.intern_str("B");
    let a = pool.declare_error(DeclId::synthetic(10), a_name);
    let b = pool.declare_error(DeclId::synthetic(11), b_name);
    pool.define_error(
        a,
        ryo_core::types::EnumVariantDef {
            name: a_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    pool.define_error(
        b,
        ryo_core::types::EnumVariantDef {
            name: b_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let family = DeclId::synthetic(20);
    let first = pool.error_family(family, &[a]);
    let second = pool.error_family(family, &[b]);
    let mut builder = ryo_core::uir::UirBuilder::new();
    for name in ["f", "g"] {
        let success = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
        let inferred = builder.type_error_union(&[], success, true, Span::EMPTY);
        builder.add_function(
            pool.intern_str(name),
            vec![],
            Some(inferred),
            &[],
            Span::EMPTY,
        );
    }
    let uir = builder.finish().with_layout_context(&pool);
    let sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        std::path::Path::new("test.ryo"),
        &mut context,
    );
    let f = sema.declaration_ids.functions[0];
    let g = sema.declaration_ids.functions[1];
    let mut sema = sema.prepare().expect("preparation");
    let g_index = sema.body_index(g);
    sema.units_mut().get_mut(f).initialize_inference();
    sema.units_mut().get_mut(g).initialize_inference();
    sema.units_mut()
        .get_mut(f)
        .inference_mut()
        .family_dependencies
        .push(ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: second,
            members: vec![b],
        });
    sema.units_mut()
        .get_mut(f)
        .inference_mut()
        .members
        .extend([a, b]);
    sema.units_mut()
        .get_mut(f)
        .inference_mut()
        .dependencies
        .push(g);
    sema.units_mut()
        .get_mut(g)
        .inference_mut()
        .family_dependencies
        .push(ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: first,
            members: vec![a],
        });
    let g_tir = ryo_core::tir::TirBuilder::new(
        uir.func_bodies[g_index].name,
        vec![],
        sema.units().get(g).signature().return_type,
        Span::EMPTY,
    )
    .with_decl(g)
    .finish(&[]);
    let g_unit = sema.units_mut().get_mut(g);
    assert!(g_unit.begin_body());
    g_unit.store_result(g_tir);
    g_unit.mark_resolved();

    sema.resolve_decl(f);

    assert!(sema.sink.has_errors());
    assert_eq!(sema.units().get(f).state(), DeclState::Failed);
    assert!(sema.units().get(f).result().is_none());
    assert!(
        sema.units()
            .get(f)
            .inference()
            .expect("inference state")
            .final_union
            .is_none()
    );
}

#[test]
fn non_inferred_drive_leaves_inference_uninitialized() {
    let src = "fn answer() -> int:\n\treturn 1\n\nfn main():\n\tprint(answer())\n";
    let (uir, mut pool, astgen_diags) = lower(src);
    assert!(astgen_diags.is_empty(), "got {astgen_diags:?}");
    let mut sink = DiagSink::new();
    let mut context = CompilationContext::new();
    let sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        src,
        Path::new("<test>"),
        &mut context,
    );
    let mut sema = sema.prepare().expect("preparation");
    sema.drive();

    for unit in sema.units().iter() {
        assert!(unit.inference().is_none());
        assert_eq!(unit.state(), DeclState::Resolved);
        assert!(unit.result().is_some());
    }
}

#[test]
fn finalization_failure_releases_dependent_recovery() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let mut sink = DiagSink::new();
    let a_name = pool.intern_str("A");
    let b_name = pool.intern_str("B");
    let a = pool.declare_error(DeclId::synthetic(10), a_name);
    let b = pool.declare_error(DeclId::synthetic(11), b_name);
    pool.define_error(
        a,
        ryo_core::types::EnumVariantDef {
            name: a_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    pool.define_error(
        b,
        ryo_core::types::EnumVariantDef {
            name: b_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let family = DeclId::synthetic(20);
    let first = pool.error_family(family, &[a]);
    let second = pool.error_family(family, &[b]);
    let f_name = pool.intern_str("f");
    let g_name = pool.intern_str("g");
    let caller_name = pool.intern_str("caller");

    let mut builder = ryo_core::uir::UirBuilder::new();
    let call_g = builder.call(g_name, &[], Span::EMPTY);
    let f_stmt = builder.unary(InstTag::ExprStmt, call_g, Span::EMPTY);
    let f_success = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
    let f_inferred = builder.type_error_union(&[], f_success, true, Span::EMPTY);
    builder.add_function(f_name, vec![], Some(f_inferred), &[f_stmt], Span::EMPTY);
    let g_success = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
    let g_inferred = builder.type_error_union(&[], g_success, true, Span::EMPTY);
    builder.add_function(g_name, vec![], Some(g_inferred), &[], Span::EMPTY);
    let call_f = builder.call(f_name, &[], Span::EMPTY);
    let caller_stmt = builder.unary(InstTag::ExprStmt, call_f, Span::EMPTY);
    builder.add_function(caller_name, vec![], None, &[caller_stmt], Span::EMPTY);
    let uir = builder.finish().with_layout_context(&pool);
    let sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        std::path::Path::new("test.ryo"),
        &mut context,
    );
    let f = sema.declaration_ids.functions[0];
    let g = sema.declaration_ids.functions[1];
    let caller = sema.declaration_ids.functions[2];
    let mut sema = sema.prepare().expect("preparation");
    sema.units_mut().get_mut(f).initialize_inference();
    sema.units_mut().get_mut(g).initialize_inference();
    sema.units_mut()
        .get_mut(f)
        .inference_mut()
        .family_dependencies
        .push(ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: second,
            members: vec![b],
        });
    sema.units_mut().get_mut(f).inference_mut().members.push(b);
    sema.units_mut()
        .get_mut(f)
        .inference_mut()
        .dependencies
        .push(g);
    sema.units_mut()
        .get_mut(g)
        .inference_mut()
        .family_dependencies
        .push(ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: first,
            members: vec![a],
        });
    sema.units_mut().get_mut(g).inference_mut().members.push(a);

    sema.drive();

    assert_eq!(sema.units().get(g).state(), DeclState::Resolved);
    assert_eq!(sema.units().get(f).state(), DeclState::Failed);
    assert!(sema.units().get(f).result().is_none());
    assert!(
        sema.units()
            .get(f)
            .inference()
            .expect("inference state")
            .final_union
            .is_none()
    );
    let caller_unit = sema.units().get(caller);
    assert_eq!(caller_unit.state(), DeclState::Resolved);
    let recovery = caller_unit.result().expect("dependent recovery TIR");
    assert!(
        recovery
            .instructions
            .iter()
            .any(|inst| inst.tag == TirTag::Unreachable),
        "dependent must retain diagnostic-only recovery TIR"
    );
    let report = sema.finish();
    assert!(
        report.tirs.iter().any(|tir| {
            tir.name == caller_name
                && tir
                    .instructions
                    .iter()
                    .any(|inst| inst.tag == TirTag::Unreachable)
        }),
        "publication must retain dependent recovery TIR"
    );
    assert!(
        !report.tirs.iter().any(|tir| tir.name == f_name),
        "failed declaration must not be published"
    );
    let diags = sink.into_diags();
    assert!(
        diags
            .iter()
            .any(|diag| diag.message.contains("conflicting revisions")),
        "missing finalization failure: {diags:?}"
    );
    assert!(
        !diags
            .iter()
            .any(|diag| diag.message.contains("scheduler stalled")),
        "dependent was not released: {diags:?}"
    );
}
