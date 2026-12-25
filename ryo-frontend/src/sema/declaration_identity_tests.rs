use super::preparation::SemaPreparation;
use super::*;
use crate::astgen;
use ryo_core::compilation::CompilationContext;
use ryo_core::uir::{CallView, ExtraList, InstRef, InstTag, Uir};
use std::path::PathBuf;

fn lower(context: &mut CompilationContext, input: &str) -> (Uir, InternPool, DiagSink) {
    let source_id = context.register_source(PathBuf::from("test.ryo"), input.into());
    lower_source(context, source_id)
}

fn lower_source(
    context: &CompilationContext,
    source_id: ryo_core::source::SourceId,
) -> (Uir, InternPool, DiagSink) {
    let source = context.sources().get(source_id).unwrap();
    let mut pool = InternPool::new();
    let (program, parse_diags) =
        crate::parse::parse_source_with_source(source, &mut pool).expect("parse");
    assert!(parse_diags.is_empty());
    let mut sink = DiagSink::new();
    let uir = astgen::generate(&program, &mut pool, &mut sink);
    (uir, pool, sink)
}

fn prepare_first_call(sema: &mut Sema<'_>, uir: &Uir) -> CallPlan {
    for (index, inst) in uir.instructions.iter().enumerate().skip(1) {
        if inst.tag == InstTag::ErrorConstruct {
            let (name, _, _, view) = uir.error_construct_view(InstRef::from_raw(index as u32));
            if !view.form.positional || view.fields().next().is_none() {
                continue;
            }
            let words = view.fields().map(|(_, arg)| arg.raw()).collect::<Vec<_>>();
            let view = CallView {
                name,
                args: ExtraList::new(&words),
            };
            return prepare_call(sema, &view, Span::EMPTY);
        }
    }
    panic!("expected a direct call")
}

#[test]
fn direct_call_resolution_uses_declaration_identity() {
    let input = "fn fact(n: int) -> int:\n\tif n <= 1:\n\t\treturn 1\n\treturn n * fact(n - 1)\nfn main():\n\tprint(fact(3))\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    sema.resolve_signatures();
    let name = sema.pool.intern_str("fact");
    let decl = sema.name_to_decl[&name];

    assert_eq!(
        sema.units().get(decl).signature().return_type,
        sema.pool.int()
    );
    let plan = prepare_first_call(&mut sema, &uir);
    match plan {
        CallPlan::User { callee, .. } => assert_eq!(callee, decl),
        _ => panic!("expected user call"),
    }
    assert_eq!(
        sema.context.declarations().name(decl).unwrap(),
        sema.pool.str(name)
    );
}

#[test]
fn same_name_in_separate_contexts_is_not_conflated() {
    let input = "fn same() -> int:\n\treturn 1\nfn main():\n\tprint(same())\n";
    let mut first = CompilationContext::new();
    let (first_uir, mut first_pool, mut first_sink) = lower(&mut first, input);
    let first_sema = SemaPreparation::new(
        &first_uir,
        &mut first_pool,
        &mut first_sink,
        input,
        Path::new("first.ryo"),
        &mut first,
    );
    let mut second = CompilationContext::new();
    let (second_uir, mut second_pool, mut second_sink) = lower(&mut second, input);
    let second_sema = SemaPreparation::new(
        &second_uir,
        &mut second_pool,
        &mut second_sink,
        input,
        Path::new("second.ryo"),
        &mut second,
    );
    let first_name = first_sema.pool.find_str("same").unwrap();
    let second_name = second_sema.pool.find_str("same").unwrap();
    let first_id = first_sema.name_to_decl[&first_name];
    let second_id = second_sema.name_to_decl[&second_name];

    assert_eq!(first_id.index(), second_id.index());
    assert_ne!(first_id, second_id);
    assert!(first.declarations().get(second_id).is_err());
    assert!(second.declarations().get(first_id).is_err());
    assert_eq!(
        first.declarations().get(first_id).unwrap().span.source,
        first_uir.func_bodies[0].span.source
    );
    assert_eq!(
        second.declarations().get(second_id).unwrap().span.source,
        second_uir.func_bodies[0].span.source
    );
}

#[test]
fn conflicting_registration_emits_internal_error_without_tirs() {
    let input = "fn main():\n\tpass\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let first = Sema::run_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!first.tirs.is_empty());
    uir.func_bodies[0].name = pool.intern_str("other");

    let report = Sema::run_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );

    assert!(report.tirs.is_empty());
    assert!(
        sink.into_diags()
            .iter()
            .any(|diag| diag.code == DiagCode::InternalError)
    );
}

#[test]
fn source_revision_recompiles_direct_recursive_and_inferred_calls() {
    let cases = [
        (
            "direct",
            "fn twice(value: int) -> int:\n\treturn value * 2\nfn main():\n\tprint(twice(2))\n",
            "fn twice(value: int) -> int:\n\treturn value * 2\nfn main():\n\tprint(twice(3))\n",
        ),
        (
            "recursive",
            "fn fact(n: int) -> int:\n\tif n <= 1:\n\t\treturn 1\n\treturn n * fact(n - 1)\nfn main():\n\tprint(fact(3))\n",
            "fn fact(n: int) -> int:\n\tif n <= 1:\n\t\treturn 1\n\treturn n * fact(n - 1)\nfn main():\n\tprint(fact(4))\n",
        ),
        (
            "inferred",
            "error Failure\nfn fail() -> !int:\n\treturn Failure\nfn forward() -> !int:\n\tvalue = try fail()\n\treturn value\nfn main():\n\tvalue = forward() catch:\n\t\tFailure: 7\n\tprint(value)\n",
            "error Failure\nfn fail() -> !int:\n\treturn Failure\nfn forward() -> !int:\n\tvalue = try fail()\n\treturn value\nfn main():\n\tvalue = forward() catch:\n\t\tFailure: 8\n\tprint(value)\n",
        ),
    ];

    for (name, first_input, second_input) in cases {
        let mut context = CompilationContext::new();
        let (first_uir, mut first_pool, mut first_sink) = lower(&mut context, first_input);
        let first_tirs = analyze_with_pool(
            &first_uir,
            &mut first_pool,
            &mut first_sink,
            first_input,
            Path::new("test.ryo"),
            &mut context,
        );
        assert!(!first_sink.has_errors(), "{name} first revision");

        let old_source = first_uir.func_bodies[0].span.source;
        let new_source = context
            .replace_source(old_source, second_input.into())
            .unwrap();
        let (second_uir, mut second_pool, mut second_sink) = lower_source(&context, new_source);
        let second_tirs = analyze_with_pool(
            &second_uir,
            &mut second_pool,
            &mut second_sink,
            second_input,
            Path::new("test.ryo"),
            &mut context,
        );

        assert!(!second_sink.has_errors(), "{name} second revision");
        assert_eq!(second_tirs.len(), first_tirs.len(), "{name}");
        for (first, second) in first_tirs.iter().zip(&second_tirs) {
            assert_ne!(first.decl, second.decl, "{name}");
        }

        let expected_calls: &[(&str, &str)] = match name {
            "direct" => &[("main", "twice")],
            "recursive" => &[("fact", "fact"), ("main", "fact")],
            "inferred" => &[("forward", "fail"), ("main", "forward")],
            _ => unreachable!(),
        };
        for &(caller, target) in expected_calls {
            let caller_name = second_pool.find_str(caller).unwrap();
            let target_name = second_pool.find_str(target).unwrap();
            let caller_body = second_tirs
                .iter()
                .find(|tir| tir.name == caller_name)
                .expect("expected caller body");
            let target_body = second_tirs
                .iter()
                .find(|tir| tir.name == target_name)
                .expect("expected callee body");
            let has_current_call =
                caller_body
                    .instructions
                    .iter()
                    .enumerate()
                    .skip(1)
                    .any(|(index, inst)| {
                        inst.tag == ryo_core::tir::TirTag::Call
                            && caller_body
                                .call_view(ryo_core::tir::TirRef::from_raw(index as u32))
                                .callee
                                == Some(target_body.decl)
                    });
            assert!(
                has_current_call,
                "{name}: {caller} must call the new {target}"
            );
        }
        let analyzed = crate::pipeline::BuiltProgram::build(second_tirs, &second_pool)
            .analyze(&second_pool, &mut DiagSink::new())
            .expect("second revision must produce compatible artifacts");
        let _ready = analyzed
            .require_backend_transition_with_pool(&context, &second_pool)
            .unwrap_or_else(|error| {
                panic!("{name}: second revision must pass backend preparation: {error}")
            });
    }
}

#[test]
fn built_program_rejects_tir_from_another_pool() {
    let input = "fn main():\n\tprint(\"one\")\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors());
    let mut other_pool = InternPool::new();
    other_pool.intern_str("main");
    other_pool.intern_str("print");
    other_pool.intern_str("two");
    for index in 0..32 {
        other_pool.intern_str(&format!("padding{index}"));
    }

    let error = crate::pipeline::BuiltProgram::build(tirs, &other_pool)
        .analyze(&other_pool, &mut DiagSink::new())
        .expect_err("TIR must not be interpreted through another pool");
    assert!(format!("{error:?}").contains("TIR belongs"), "{error:?}");
}

#[test]
fn source_revision_recompiles_implicit_main_for_backend() {
    let first_input = "print(1)\n";
    let second_input = "print(2)\n";
    let mut context = CompilationContext::new();
    let (first_uir, mut first_pool, mut first_sink) = lower(&mut context, first_input);
    let old_source = first_uir.func_bodies[0].span.source;
    let first_tirs = analyze_with_pool(
        &first_uir,
        &mut first_pool,
        &mut first_sink,
        first_input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors());
    assert!(!first_tirs.is_empty());

    let new_source = context
        .replace_source(old_source, second_input.into())
        .unwrap();
    let (second_uir, mut second_pool, mut second_sink) = lower_source(&context, new_source);
    assert_eq!(second_uir.func_bodies[0].span.source, new_source);
    let second_tirs = analyze_with_pool(
        &second_uir,
        &mut second_pool,
        &mut second_sink,
        second_input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!second_sink.has_errors());
    assert_eq!(second_tirs.len(), 1);
    assert_eq!(second_tirs[0].name, second_pool.find_str("main").unwrap());

    let analyzed = crate::pipeline::BuiltProgram::build(second_tirs, &second_pool)
        .analyze(&second_pool, &mut second_sink)
        .expect("implicit main should analyze");
    assert!(
        analyzed
            .require_backend_transition_with_pool(&context, &second_pool)
            .is_ok()
    );
}

#[test]
fn empty_implicit_main_tracks_source_revisions() {
    let mut context = CompilationContext::new();
    let old_source = context.register_source(PathBuf::from("test.ryo"), String::new());
    let (uir, mut pool, mut sink) = lower_source(&context, old_source);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors());

    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut sink)
        .expect("empty implicit main should analyze");
    assert_eq!(analyzed.tirs().len(), 1);
    assert_eq!(analyzed.tirs()[0].name, pool.find_str("main").unwrap());
    assert!(
        analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .is_ok()
    );

    let new_source = context
        .replace_source(old_source, "print(1)\n".into())
        .unwrap();
    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("the empty old revision must become stale");
    assert!(error.contains("stale declaration"), "{error}");

    let (new_uir, mut new_pool, mut new_sink) = lower_source(&context, new_source);
    let new_tirs = analyze_with_pool(
        &new_uir,
        &mut new_pool,
        &mut new_sink,
        "print(1)\n",
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!new_sink.has_errors());
    let replacement = crate::pipeline::BuiltProgram::build(new_tirs, &new_pool)
        .analyze(&new_pool, &mut new_sink)
        .expect("replacement implicit main should analyze");
    assert_eq!(replacement.tirs().len(), 1);
    assert_eq!(
        replacement.tirs()[0].name,
        new_pool.find_str("main").unwrap()
    );
    assert!(
        replacement
            .require_backend_transition_with_pool(&context, &new_pool)
            .is_ok()
    );
}

#[test]
fn flow_rejects_use_outside_binding_scope() {
    let mut pool = InternPool::new();
    let name = pool.intern_str("main");
    let binding_name = pool.intern_str("inner");
    let int = pool.int();
    let void = pool.void();
    let span = Span::EMPTY;
    let mut builder =
        ryo_core::tir::TirBuilder::new(name, vec![], void, span).with_layout_context(&pool);
    let inner = builder.register_binding(ryo_core::tir::BindingInfo::new(
        binding_name,
        int,
        ryo_core::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ryo_core::tir::ScopeId::from_index(7),
        span,
    ));
    let cond = builder.bool_const(true, pool.bool_(), span);
    let one = builder.int_const(1, int, span);
    let decl = builder.var_decl(inner, false, int, one, span);
    let branch = builder.if_stmt(cond, &[decl], &[], None, void, span);
    let read = builder.var(inner, int, span);
    let statement = builder.unary(ryo_core::tir::TirTag::ExprStmt, void, read, span);
    let tir = builder.finish(&[branch, statement]);

    let error = crate::pipeline::BuiltProgram::build(vec![tir], &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect_err("an inner-scope binding must not escape through Flow publication");
    assert!(
        format!("{error:?}").contains("outside binding scope"),
        "{error:?}"
    );
}

#[test]
fn flow_preserves_reserved_binding_recovery() {
    let cases = [
        (
            "parameter",
            "fn f(__ryo_p: int) -> int:\n\treturn __ryo_p\n\nfn main():\n\tprint(f(1))\n",
        ),
        ("local", "fn main():\n\t__ryo_value = 1\n"),
        ("annotated local", "fn main():\n\t__ryo_value: int = 1\n"),
    ];
    for (label, input) in cases {
        let mut context = CompilationContext::new();
        let (uir, mut pool, mut sink) = lower(&mut context, input);
        let tirs = analyze_with_pool(
            &uir,
            &mut pool,
            &mut sink,
            input,
            Path::new("test.ryo"),
            &mut context,
        );
        let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
            .analyze(&pool, &mut sink)
            .unwrap_or_else(|error| panic!("{label}: recovery must not become an ICE: {error}"));
        assert!(!analyzed.tirs().is_empty(), "{label}");
        let diags = sink.into_diags();
        assert!(
            diags
                .iter()
                .any(|diag| diag.code == DiagCode::ReservedIdentifier),
            "{label}: missing reserved-name diagnostic: {diags:?}"
        );
        assert!(
            !diags
                .iter()
                .any(|diag| diag.code == DiagCode::InternalError),
            "{label}: recovery emitted an internal error: {diags:?}"
        );
    }
}

#[test]
fn backend_rejects_stale_nominal_source() {
    let input = "struct Inner:\n\tvalue: int\nstruct Outer:\n\tinner: Inner\nfn take(value: Outer):\n\treturn\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("point.ryo"), "point".into());
    uir.struct_decls[0].span = Span::in_source(nominal_source, 0, 1);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current nominal artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current nominal source must be accepted");

    context
        .replace_source(nominal_source, "replacement".into())
        .unwrap();

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("stale nominal dependencies must not reach the backend");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_old_nominal_type_after_layout_revision() {
    let input = "struct Point:\n\tvalue: int\nfn take(value: Point):\n\treturn\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("point.ryo"), "point".into());
    uir.struct_decls[0].span = Span::in_source(nominal_source, 0, 1);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current nominal artifacts should analyze");
    let point = analyzed
        .tirs()
        .iter()
        .find(|tir| !tir.params.is_empty())
        .unwrap()
        .params[0]
        .ty;
    let view = pool.struct_view(point);
    let revised = pool.define_struct(
        point,
        view.name,
        &[(view.fields[0].name, pool.str_())],
        ryo_core::types::StructFlags::default(),
    );
    let decl = pool.nominal_declaration(revised).unwrap();
    assert_ne!(point, revised);
    assert_eq!(pool.nominal_declaration(point), Some(decl));

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("non-current nominal revisions must not be published");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_stale_error_member_in_return_type() {
    let input = "error IoError\nfn fail() -> IoError!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("error.ryo"), "error".into());
    uir.error_decls[0].span = Span::in_source(nominal_source, 0, 1);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current error-union artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current error member must be accepted");

    context
        .replace_source(nominal_source, "replacement".into())
        .unwrap();

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("return-type error members must retain source provenance");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_stale_error_family_in_return_type() {
    let input = "errors IoError:\n\tFailed\n\tOther\nfn fail() -> IoError!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("family.ryo"), "family".into());
    uir.error_families[0].span = Span::in_source(nominal_source, 0, 1);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current error-family artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current error family must be accepted");

    context
        .replace_source(nominal_source, "replacement".into())
        .unwrap();

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("return-type error families must retain source provenance");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_stale_family_in_composite_union() {
    let input = "errors F:\n\tA\n\tB\nerror E\nfn fail() -> (F | E)!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("family.ryo"), "family".into());
    uir.error_families[0].span = Span::in_source(nominal_source, 0, 1);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current composite-family artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current composite family must be accepted");

    context
        .replace_source(nominal_source, "replacement".into())
        .unwrap();

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("composite unions must retain family provenance");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_revised_family_in_composite_union() {
    let input = "errors F:\n\tA\n\tB\nerror E\nfn fail() -> (F | E)!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current composite-family artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current composite family must be accepted");

    let members = declarations
        .errors
        .iter()
        .map(|&decl| pool.nominal_type(decl).unwrap())
        .collect::<Vec<_>>();
    pool.error_family(declarations.error_families[0], &members);

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("a changed family revision must invalidate its composite unions");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_retains_singleton_family_provenance_in_composite_union() {
    let input = "errors F:\n\tA\nerror E\nfn fail() -> (F | E)!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("family.ryo"), "family".into());
    uir.error_families[0].span = Span::in_source(nominal_source, 0, 1);
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("singleton-family artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("a current singleton family must be accepted");

    context
        .replace_source(nominal_source, "replacement".into())
        .unwrap();

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("a singleton family must retain source provenance");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_revised_singleton_family_in_composite_union() {
    let input = "errors F:\n\tA\nerror E\nfn fail() -> (F | E)!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("singleton-family artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("a current singleton family must be accepted");

    let original = pool.nominal_type(declarations.errors[0]).unwrap();
    let initial_revision = pool.nominal_type(declarations.error_families[0]).unwrap();
    let replacement = pool.nominal_type(declarations.errors[1]).unwrap();
    pool.error_family(declarations.error_families[0], &[replacement]);

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("a changed singleton family must invalidate its composite unions");
    assert!(error.contains("stale nominal declaration"), "{error}");

    let restored = pool.error_family(declarations.error_families[0], &[original]);
    assert_ne!(initial_revision, restored);
    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("restoring members must not publish an older family revision");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_stale_family_in_inferred_composite_union() {
    let input = "errors F:\n\tA\n\tB\nerror E\nfn inner() -> F!int:\n\treturn F.A\nfn outer(flag: bool) -> !int:\n\tif flag:\n\t\treturn try inner()\n\treturn E\n";
    let mut context = CompilationContext::new();
    let (mut uir, mut pool, mut sink) = lower(&mut context, input);
    let nominal_source = context.register_source(PathBuf::from("family.ryo"), "family".into());
    uir.error_families[0].span = Span::in_source(nominal_source, 0, 1);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("inferred composite-family artifacts should analyze");
    let outer = analyzed
        .tirs()
        .iter()
        .find(|tir| pool.str(tir.name) == "outer")
        .unwrap();
    let error_set = pool.error_union_view(outer.return_type).error_set;
    let expected_members = declarations.errors[..2]
        .iter()
        .map(|&decl| pool.nominal_type(decl).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        pool.error_family_dependencies(error_set),
        &[ryo_core::types::ErrorFamilyDependency {
            declaration: declarations.error_families[0],
            revision: pool.nominal_type(declarations.error_families[0]).unwrap(),
            members: expected_members,
        }]
    );
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("a current inferred composite family must be accepted");

    context
        .replace_source(nominal_source, "replacement".into())
        .unwrap();

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("inferred composite unions must retain family provenance");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_stale_family_in_match_binding_payload() {
    let input = "errors F:\n\tA\n\tB\nfn inspect() -> int:\n\treturn 0\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let _ = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let family_decl = declarations.error_families[0];
    let family = pool.nominal_type(family_decl).unwrap();
    let structural = pool.error_set(&pool.error_set_view(family).members);
    let inspect_decl = declarations.functions[0];
    let span = context.declarations().get(inspect_decl).unwrap().span;
    let name = pool.intern_str("inspect");
    let field = pool.intern_str("value");
    let holder = pool.anon_struct(&[(field, structural)]);
    let mut builder = ryo_core::tir::TirBuilder::new(name, vec![], pool.int(), span)
        .with_decl(inspect_decl)
        .with_layout_context(&pool);
    let binding = builder.register_binding(ryo_core::tir::BindingInfo::new(
        pool.intern_str("code"),
        structural,
        ryo_core::tir::BindingKind::Local {
            mutable: false,
            borrowed: false,
        },
        ryo_core::tir::ScopeId::from_index(0),
        span,
    ));
    let error = builder.enum_lit(structural, 0, false, &[], span);
    let scrutinee = builder.struct_lit(holder, &[(0, error)], span);
    let body = builder.int_const(0, pool.int(), span);
    let matched = builder.match_expr(
        scrutinee,
        pool.int(),
        &[ryo_core::tir::TypedMatchArm {
            span,
            discriminant: ryo_core::tir::Discriminant::Wildcard,
            bindings: &[ryo_core::tir::MatchBinding {
                field_index: 0,
                id: binding,
                ty: structural,
            }],
            guards: &[],
            body: ryo_core::tir::TypedMatchBody::Expr(body),
        }],
        span,
    );
    let end = builder.unary(ryo_core::tir::TirTag::Return, pool.int(), matched, span);
    let mut inspect = builder.finish(&[end]);
    let decoded = inspect.try_match_view(matched).unwrap();
    assert_eq!(decoded.arm(0).bindings().next().unwrap().ty, structural);
    let ryo_core::tir::TirData::Extra(range) = inspect.instructions[matched.index()].data else {
        unreachable!()
    };
    inspect.extra[range.offset as usize
        + ryo_core::tir::match_extra::ARMS_START
        + ryo_core::tir::match_extra::DISC_PAYLOAD
        + ryo_core::tir::match_extra::BINDINGS
        + 2] = family.raw();

    let analyzed = crate::pipeline::BuiltProgram::build(vec![inspect], &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("a current compatible match-binding payload should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("a current family payload should publish");

    let third_name = pool.intern_str("C");
    let third = pool.declare_error(ryo_core::declaration::DeclId::synthetic(1_000), third_name);
    pool.define_error(
        third,
        ryo_core::types::EnumVariantDef {
            name: third_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let mut members = pool.error_set_view(family).members;
    members.push(third);
    let revised = pool.error_family(family_decl, &members);
    assert_ne!(family, revised);

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("stale side-arena family revisions must not publish");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_rejects_stale_family_in_destructure_payload() {
    let input = "errors F:\n\tA\n\tB\nfn inspect() -> int:\n\treturn 0\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let _ = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let family_decl = declarations.error_families[0];
    let family = pool.nominal_type(family_decl).unwrap();
    let structural = pool.error_set(&pool.error_set_view(family).members);
    let inspect_decl = declarations.functions[0];
    let span = context.declarations().get(inspect_decl).unwrap().span;
    let name = pool.intern_str("inspect");
    let field = pool.intern_str("value");
    let holder = pool.anon_struct(&[(field, structural)]);
    let mut builder = ryo_core::tir::TirBuilder::new(name, vec![], pool.int(), span)
        .with_decl(inspect_decl)
        .with_layout_context(&pool);
    let error = builder.enum_lit(structural, 0, false, &[], span);
    let rhs = builder.struct_lit(holder, &[(0, error)], span);
    let plan = builder.destructure(rhs, &[(0, None, structural)], span);
    let body = builder.int_const(0, pool.int(), span);
    let end = builder.unary(ryo_core::tir::TirTag::Return, pool.int(), body, span);
    let mut inspect = builder.finish(&[plan, end]);
    let decoded = inspect.try_destructure_view(plan).unwrap();
    assert_eq!(decoded.fields[0].ty, structural);
    let ryo_core::tir::TirData::Extra(range) = inspect.instructions[plan.index()].data else {
        unreachable!()
    };
    inspect.extra[range.offset as usize + 4] = family.raw();

    let analyzed = crate::pipeline::BuiltProgram::build(vec![inspect], &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("a current compatible destructure payload should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("a current family payload should publish");

    let third_name = pool.intern_str("C");
    let third = pool.declare_error(ryo_core::declaration::DeclId::synthetic(1_000), third_name);
    pool.define_error(
        third,
        ryo_core::types::EnumVariantDef {
            name: third_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let mut members = pool.error_set_view(family).members;
    members.push(third);
    let revised = pool.error_family(family_decl, &members);
    assert_ne!(family, revised);

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("stale destructure family revisions must not publish");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn backend_distinguishes_singleton_family_from_its_member() {
    let input = "errors F:\n\tA\nerror B\nfn member() -> F.A!int:\n\treturn F.A\nfn alias() -> F!int:\n\treturn F.A\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let member = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "member")
        .unwrap()
        .clone();
    let alias = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "alias")
        .unwrap()
        .clone();
    let member_program = crate::pipeline::BuiltProgram::build(vec![member], &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("member-specific body should analyze");
    let alias_program = crate::pipeline::BuiltProgram::build(vec![alias], &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("family-alias body should analyze");
    let _ready = member_program
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current member-specific body must publish");
    let _ready = alias_program
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current family-alias body must publish");

    let members = declarations
        .errors
        .iter()
        .map(|&decl| pool.nominal_type(decl).unwrap())
        .collect::<Vec<_>>();
    pool.error_family(declarations.error_families[0], &members);

    let _ready = member_program
        .require_backend_transition_with_pool(&context, &pool)
        .expect("family revision must not invalidate a member-specific body");
    let error = alias_program
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("family revision must invalidate a retained family-alias body");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn inferred_match_join_preserves_family_in_both_arm_orders() {
    let input = "errors F:\n\tA\nfn member() -> F.A!int:\n\treturn 2\nfn alias() -> F!int:\n\treturn 1\nfn member_first() -> !int:\n\treturn match true:\n\t\ttrue: member()\n\t\tfalse: alias()\nfn alias_first() -> !int:\n\treturn match true:\n\t\ttrue: alias()\n\t\tfalse: member()\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let declarations = context
        .semantic_parts()
        .1
        .register_declarations(&uir, &pool)
        .unwrap();
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sink.has_errors(), "{sink:?}");
    let family = declarations.error_families[0];
    let revision = pool.nominal_type(family).unwrap();
    let expected_members = pool.error_set_view(revision).members;

    for name in ["member_first", "alias_first"] {
        let tir = tirs.iter().find(|tir| pool.str(tir.name) == name).unwrap();
        let error_set = pool.error_union_view(tir.return_type).error_set;
        assert_eq!(
            pool.error_set_view(error_set).members,
            expected_members,
            "{name}"
        );
        assert_eq!(
            pool.error_family_dependencies(error_set),
            &[ryo_core::types::ErrorFamilyDependency {
                declaration: family,
                revision,
                members: expected_members.clone(),
            }],
            "{name}"
        );
    }

    let analyzed = crate::pipeline::BuiltProgram::build(tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("joined match artifacts must analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("joined match artifacts must publish");
}

#[test]
fn context_only_sema_rejects_uir_from_another_context() {
    let input = "fn custom():\n\treturn\n";
    let (uir, _source_pool, _astgen_diags) = super::tests::lower(input);
    let mut foreign_context = CompilationContext::new();
    let mut sink = DiagSink::new();

    let tirs = analyze(
        &uir,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut foreign_context,
    );

    assert!(tirs.is_empty());
    assert!(foreign_context.declarations().is_empty());
    let diags = sink.into_diags();
    assert!(
        diags.iter().any(|diag| {
            diag.code == DiagCode::InternalError
                && diag.message.contains("different type and layout context")
        }),
        "{diags:?}"
    );
}

#[test]
fn same_named_declarations_have_independent_units() {
    let input = "fn same() -> int:\n\treturn 1\n\nfn same() -> str:\n\treturn \"second\"\n";
    let mut context = CompilationContext::new();
    let (uir, mut pool, mut sink) = lower(&mut context, input);
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    )
    .prepare()
    .expect("preparation");

    let first = sema.declaration_ids.functions[0];
    let second = sema.declaration_ids.functions[1];
    assert_ne!(first, second);
    assert_eq!(sema.units().get(first).body(), 0);
    assert_eq!(sema.units().get(second).body(), 1);
    assert_eq!(
        sema.units().get(first).signature().return_type,
        sema.pool.int()
    );
    assert_eq!(
        sema.units().get(second).signature().return_type,
        sema.pool.str_()
    );

    sema.drive();
    for (decl, return_type) in [(first, sema.pool.int()), (second, sema.pool.str_())] {
        let unit = sema.units().get(decl);
        assert_eq!(unit.state(), DeclState::Resolved);
        let result = unit.result().expect("resolved declaration result");
        assert_eq!(result.decl, decl);
        assert_eq!(result.return_type, return_type);
    }
}
