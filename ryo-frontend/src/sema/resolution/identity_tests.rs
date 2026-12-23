use super::super::preparation::SemaPreparation;
use super::*;
use crate::astgen;
use ryo_core::compilation::CompilationContext;
use ryo_core::diag::DiagSink;
use ryo_core::source::SourceId;
use ryo_core::types::InternPool;
use ryo_core::uir::Uir;
use std::path::{Path, PathBuf};

fn lower_source_with_pool(
    context: &CompilationContext,
    source_id: SourceId,
    pool: &mut InternPool,
) -> (Uir, DiagSink) {
    let source = context.sources().get(source_id).unwrap();
    let (program, parse_diags) =
        crate::parse::parse_source_with_source(source, pool).expect("parse");
    assert!(parse_diags.is_empty());
    let mut sink = DiagSink::new();
    let uir = astgen::generate(&program, pool, &mut sink);
    (uir, sink)
}

#[test]
fn resolver_progress_and_cycles_use_declaration_ids() {
    let input = "struct Node:\n\tnext: Node\n\tlater: Later\nstruct Later:\n\tvalue: int\nfn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let node_decl = sema.declaration_ids.structs[0];
    let mut resolver = NominalResolver::new(&mut sema);
    resolver.declare_all();
    resolver.set_state(node_decl, DefState::InProgress);
    let mut work = Vec::new();

    let completed = resolver.define_struct(0, &mut work);

    assert!(completed.is_none());
    assert!(resolver.field_progress.contains_key(&(node_decl, 0)));
    assert!(
        resolver
            .cycle_diagnostics
            .iter()
            .any(|&(owner, _, _, dependency)| owner == node_decl && dependency == node_decl)
    );
}

#[test]
fn error_family_revision_uses_new_member_declaration() {
    let first_input = "errors Io:\n\tFailed(int)\nfn main():\n\treturn\n";
    let second_input = "errors Io:\n\tFailed(str)\nfn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let old_source = context.register_source(PathBuf::from("test.ryo"), first_input.into());
    let mut pool = InternPool::new();
    let (first_uir, mut first_sink) = lower_source_with_pool(&context, old_source, &mut pool);
    let mut first_sema = SemaPreparation::new(
        &first_uir,
        &mut pool,
        &mut first_sink,
        first_input,
        Path::new("test.ryo"),
        &mut context,
    );
    let old_member_decl = first_sema.declaration_ids.errors[0];
    let mut first_resolver = NominalResolver::new(&mut first_sema);
    first_resolver.declare_all();
    assert_eq!(
        first_resolver.accepted_family_members[0][0],
        old_member_decl
    );
    first_resolver.define_all();
    drop(first_resolver);
    let family_name = first_sema.pool.find_str("Io").unwrap();
    let member_name = first_sema.pool.find_str("Io.Failed").unwrap();
    let old_member_type = first_sema.error_types[&member_name];
    assert_eq!(
        first_sema
            .pool
            .enum_view(old_member_type)
            .variants()
            .next()
            .unwrap()
            .fields[0]
            .ty,
        first_sema.pool.int()
    );
    drop(first_sema);

    let new_source = context
        .replace_source(old_source, second_input.into())
        .unwrap();
    let (second_uir, mut second_sink) = lower_source_with_pool(&context, new_source, &mut pool);
    let mut second_sema = SemaPreparation::new(
        &second_uir,
        &mut pool,
        &mut second_sink,
        second_input,
        Path::new("test.ryo"),
        &mut context,
    );
    let new_member_decl = second_sema.declaration_ids.errors[0];
    let mut second_resolver = NominalResolver::new(&mut second_sema);
    second_resolver.declare_all();
    assert_eq!(
        second_resolver.accepted_family_members[0][0],
        new_member_decl
    );
    second_resolver.define_all();
    let new_member_type = second_sema.pool.nominal_type(new_member_decl).unwrap();
    let new_members = &second_sema.error_families[&family_name];

    assert_ne!(old_member_decl, new_member_decl);
    assert!(new_members.contains(&new_member_type));
    assert!(!new_members.contains(&old_member_type));
    assert_eq!(
        second_sema
            .pool
            .enum_view(new_member_type)
            .variants()
            .next()
            .unwrap()
            .fields[0]
            .ty,
        second_sema.pool.str_()
    );
    assert!(!second_sema.sink.has_errors(), "{:?}", second_sema.sink);
}

#[test]
fn invalid_replay_repeats_nominal_diagnostics() {
    let input = "struct Inner:\n\tvalue: int\n#[derive(Eq)]\nstruct Outer:\n\tinner: Inner\nstruct ViewStruct:\n\tvalue: strview\nenum ViewEnum:\n\tValue(strview)\nerror ViewError(strview)\nfn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (uir, mut first_sink) = lower_source_with_pool(&context, source, &mut pool);
    crate::sema::analyze_with_pool(
        &uir,
        &mut pool,
        &mut first_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let expected_view_spans = [
        uir.struct_decls[2].fields[0].span,
        uir.enum_decls[0].variants[0].fields[0].span,
        uir.error_decls[0].payload.fields[0].span,
    ];
    let view_spans = |diags: &[ryo_core::diag::Diag]| {
        diags
            .iter()
            .filter(|diag| diag.code == DiagCode::ViewFieldType)
            .map(|diag| diag.span)
            .collect::<Vec<_>>()
    };
    let first_diags = first_sink.into_diags();
    let first_view_spans = view_spans(&first_diags);
    let first_eq_count = first_diags
        .iter()
        .filter(|diag| diag.code == DiagCode::DeriveFieldNotEq)
        .count();
    assert_eq!(first_view_spans.len(), expected_view_spans.len());
    for span in expected_view_spans {
        assert!(first_view_spans.contains(&span), "{first_diags:?}");
    }
    assert_eq!(first_eq_count, 1, "{first_diags:?}");

    let mut replay_sink = DiagSink::new();
    crate::sema::analyze_with_pool(
        &uir,
        &mut pool,
        &mut replay_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let replay_diags = replay_sink.into_diags();
    let replay_view_spans = view_spans(&replay_diags);
    let replay_eq_count = replay_diags
        .iter()
        .filter(|diag| diag.code == DiagCode::DeriveFieldNotEq)
        .count();

    assert_eq!(replay_view_spans, first_view_spans, "{replay_diags:?}");
    assert_eq!(replay_eq_count, first_eq_count, "{replay_diags:?}");
}

#[test]
fn resolver_storage_is_bounded_by_current_revision() {
    let input = "struct Point:\n\tvalue: int\nfn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (original_uir, mut original_sink) = lower_source_with_pool(&context, source, &mut pool);
    let original_ids = context
        .semantic_parts()
        .1
        .register_declarations(&original_uir, &pool)
        .unwrap();
    crate::sema::analyze_with_pool(
        &original_uir,
        &mut pool,
        &mut original_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!original_sink.has_errors(), "{original_sink:?}");

    let mut history = context.register_source(
        PathBuf::from("history.ryo"),
        "fn history():\n\treturn\n".into(),
    );
    for _ in 0..8 {
        let input = "fn history():\n\treturn\n";
        history = context.replace_source(history, input.into()).unwrap();
        let (uir, mut sink) = lower_source_with_pool(&context, history, &mut pool);
        crate::sema::analyze_with_pool(
            &uir,
            &mut pool,
            &mut sink,
            input,
            Path::new("history.ryo"),
            &mut context,
        );
        assert!(!sink.has_errors(), "{sink:?}");
    }

    let added_input = "fn added():\n\treturn\n";
    let added_source = context.register_source(PathBuf::from("added.ryo"), added_input.into());
    let added_span = Span::in_source(added_source, 0, added_input.len());
    let mut builder = ryo_core::uir::UirBuilder::new();
    let main = &original_uir.func_bodies[0];
    builder.add_function(main.name, vec![], None, &[], main.span);
    let point = &original_uir.struct_decls[0];
    let int_name = pool.find_str("int").unwrap();
    let int_expr = builder.type_name(int_name, false, point.fields[0].span);
    assert_eq!(int_expr, point.fields[0].type_expr);
    builder.add_struct_decl(point.clone());
    let added_type = builder.type_name(int_name, false, added_span);
    builder.add_struct_decl(ryo_core::uir::UirStructDecl {
        name: pool.intern_str("Added"),
        name_span: added_span,
        attrs: ryo_core::ast::StructAttrs::default(),
        fields: vec![ryo_core::uir::UirStructField {
            name: pool.intern_str("value"),
            type_expr: added_type,
            span: added_span,
        }],
        span: added_span,
        source_index: 1,
    });
    builder.add_function(pool.intern_str("added"), vec![], None, &[], added_span);
    let current_uir = builder.finish().with_layout_context(&pool);
    let mut current_sink = DiagSink::new();
    let mut sema = SemaPreparation::new(
        &current_uir,
        &mut pool,
        &mut current_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );

    assert!(sema.context.declarations().len() > 2);
    assert_eq!(sema.declaration_ids.structs[0], original_ids.structs[0]);
    let mut resolver = NominalResolver::new(&mut sema);

    assert_eq!(resolver.by_id.len(), 2);
    assert_eq!(resolver.states.len(), 2);
    resolver.declare_all();
    resolver.define_all();
    drop(resolver);
    assert!(!sema.sink.has_errors(), "{:?}", sema.sink);
    for &decl in &sema.declaration_ids.structs {
        let ty = sema.pool.nominal_type(decl).unwrap();
        assert!(sema.pool.is_defined_nominal(ty));
    }
}

fn mixed_source_uir(
    pool: &mut InternPool,
    carrier_source: SourceId,
    payload_source: SourceId,
    payload_type: &str,
) -> Uir {
    let mut builder = ryo_core::uir::UirBuilder::new();
    let carrier_span = Span::in_source(carrier_source, 0, 10);
    let payload_span = Span::in_source(payload_source, 20, 30);
    builder.add_function(pool.intern_str("main"), vec![], None, &[], carrier_span);
    let payload_type = builder.type_name(pool.intern_str(payload_type), false, payload_span);
    let carrier_type = builder.type_name(pool.intern_str("Payload"), false, carrier_span);
    let error_type = builder.type_name(pool.intern_str("Carrier"), false, carrier_span);
    builder.add_struct_decl(ryo_core::uir::UirStructDecl {
        name: pool.intern_str("Payload"),
        name_span: payload_span,
        attrs: ryo_core::ast::StructAttrs::default(),
        fields: vec![ryo_core::uir::UirStructField {
            name: pool.intern_str("value"),
            type_expr: payload_type,
            span: payload_span,
        }],
        span: payload_span,
        source_index: 0,
    });
    builder.add_struct_decl(ryo_core::uir::UirStructDecl {
        name: pool.intern_str("Carrier"),
        name_span: carrier_span,
        attrs: ryo_core::ast::StructAttrs::default(),
        fields: vec![ryo_core::uir::UirStructField {
            name: pool.intern_str("item"),
            type_expr: carrier_type,
            span: carrier_span,
        }],
        span: carrier_span,
        source_index: 1,
    });
    builder.add_error_family_decl(ryo_core::uir::UirErrorFamilyDecl {
        name: pool.intern_str("Failures"),
        name_span: carrier_span,
        member_names: vec![pool.intern_str("Failed")],
        members: vec![pool.intern_str("Failures.Failed")],
        visibility: ryo_core::ast::DeclVisibility::Module,
        span: carrier_span,
        source_index: 2,
    });
    builder.add_error_decl(ryo_core::uir::UirErrorDecl {
        name: pool.intern_str("Failures.Failed"),
        family: Some(ryo_core::uir::UirErrorMemberLink {
            family: 0,
            member: 0,
        }),
        payload: ryo_core::uir::UirEnumVariant {
            name: pool.intern_str("Failures.Failed"),
            name_span: carrier_span,
            kind: ryo_core::types::VariantKind::Named,
            fields: vec![ryo_core::uir::UirEnumField {
                name: pool.intern_str("payload"),
                type_expr: error_type,
                span: carrier_span,
            }],
            span: carrier_span,
        },
        span: carrier_span,
        source_index: 3,
    });
    builder.finish().with_layout_context(pool)
}

#[test]
fn mixed_source_dependency_gets_a_fresh_layout() {
    let mut context = CompilationContext::new();
    let carrier_source = context.register_source(PathBuf::from("carrier.ryo"), "carrier".into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let mut pool = InternPool::new();
    let first_uir = mixed_source_uir(&mut pool, carrier_source, payload_source, "int");
    let first_ids = context
        .semantic_parts()
        .1
        .register_declarations(&first_uir, &pool)
        .unwrap();
    let family_name = pool.intern_str("Failures");
    let mut first_sink = DiagSink::new();
    let mut first_sema = SemaPreparation::new(
        &first_uir,
        &mut pool,
        &mut first_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    let first_family = {
        let mut resolver = NominalResolver::new(&mut first_sema);
        resolver.declare_all();
        resolver.define_all();
        first_sema.error_families[&family_name].clone()
    };
    assert!(!first_sema.sink.has_errors(), "{:?}", first_sema.sink);
    drop(first_sema);
    let old_payload = pool.nominal_type(first_ids.structs[0]).unwrap();
    let old_carrier = pool.nominal_type(first_ids.structs[1]).unwrap();
    let old_error = pool.nominal_type(first_ids.errors[0]).unwrap();
    assert_eq!(first_family, vec![old_error]);

    let new_payload_source = context
        .replace_source(payload_source, "new payload".into())
        .unwrap();
    let second_uir = mixed_source_uir(&mut pool, carrier_source, new_payload_source, "str");
    let second_ids = context
        .semantic_parts()
        .1
        .register_declarations(&second_uir, &pool)
        .unwrap();
    let mut second_sink = DiagSink::new();
    let mut second_sema = SemaPreparation::new(
        &second_uir,
        &mut pool,
        &mut second_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    let second_family = {
        let mut resolver = NominalResolver::new(&mut second_sema);
        resolver.declare_all();
        resolver.define_all();
        second_sema.error_families[&family_name].clone()
    };
    assert!(!second_sema.sink.has_errors(), "{:?}", second_sema.sink);
    drop(second_sema);
    let new_payload = pool.nominal_type(second_ids.structs[0]).unwrap();
    let new_carrier = pool.nominal_type(second_ids.structs[1]).unwrap();
    let new_error = pool.nominal_type(second_ids.errors[0]).unwrap();

    assert_eq!(first_ids.structs[1], second_ids.structs[1]);
    assert_eq!(first_ids.errors[0], second_ids.errors[0]);
    assert_ne!(old_payload, new_payload);
    assert_ne!(old_carrier, new_carrier);
    assert_ne!(old_error, new_error);
    assert_eq!(pool.struct_view(new_carrier).fields[0].ty, new_payload);
    assert_eq!(pool.struct_view(old_carrier).fields[0].ty, old_payload);
    assert_eq!(
        pool.enum_view(new_error).variants().next().unwrap().fields[0].ty,
        new_carrier
    );
    assert_eq!(
        pool.enum_view(old_error).variants().next().unwrap().fields[0].ty,
        old_carrier
    );
    assert_eq!(second_family, vec![new_error]);
}

#[test]
fn failed_dependency_replay_does_not_publish_stale_family_layout() {
    let mut context = CompilationContext::new();
    let carrier_source = context.register_source(PathBuf::from("carrier.ryo"), "carrier".into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let mut pool = InternPool::new();
    let first_uir = mixed_source_uir(&mut pool, carrier_source, payload_source, "int");
    let first_ids = context
        .semantic_parts()
        .1
        .register_declarations(&first_uir, &pool)
        .unwrap();
    let mut first_sink = DiagSink::new();
    crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");
    let old_error = pool.nominal_type(first_ids.errors[0]).unwrap();
    let family_name = pool.intern_str("Failures");
    let member_name = pool.intern_str("Failures.Failed");

    let new_payload_source = context
        .replace_source(payload_source, "missing payload".into())
        .unwrap();
    let second_uir = mixed_source_uir(&mut pool, carrier_source, new_payload_source, "Missing");
    let second_ids = context
        .semantic_parts()
        .1
        .register_declarations(&second_uir, &pool)
        .unwrap();
    let mut second_sink = DiagSink::new();
    let mut second_sema = SemaPreparation::new(
        &second_uir,
        &mut pool,
        &mut second_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    let mut resolver = NominalResolver::new(&mut second_sema);
    resolver.declare_all();
    resolver.define_all();
    drop(resolver);

    let resolved_family = second_sema.resolve_type_name(family_name, false, Span::EMPTY);
    assert_eq!(first_ids.errors[0], second_ids.errors[0]);
    assert!(second_sema.sink.has_errors());
    assert!(!second_sema.defined_layouts.contains(&old_error));
    assert!(second_sema.error_families[&family_name].is_empty());
    let error = second_sema.pool.error_type();
    assert_eq!(resolved_family, error);
    assert_eq!(second_sema.error_types[&member_name], error);
    assert_eq!(
        second_sema.pool.nominal_type(second_ids.errors[0]),
        Some(old_error)
    );
}

#[test]
fn in_progress_family_cycle_marks_family_failed() {
    let input = "struct Holder:\n\tbad: Net.Bad\nerrors Net:\n\tBad(Net)\nfn read() -> Net!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
    let family_name = pool.intern_str("Net");
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let mut resolver = NominalResolver::new(&mut sema);
    resolver.declare_all();
    resolver.define_all();
    drop(resolver);

    let resolved = sema.resolve_type_name(family_name, false, Span::EMPTY);

    assert!(sema.sink.has_errors());
    assert!(sema.failed_error_families.contains(&family_name));
    assert_eq!(resolved, sema.pool.error_type());
}

#[test]
fn stale_nominal_analysis_does_not_register_declarations() {
    fn struct_uir(pool: &mut InternPool, source: SourceId) -> Uir {
        let span = Span::in_source(source, 0, 10);
        let mut builder = ryo_core::uir::UirBuilder::new();
        builder.add_struct_decl(ryo_core::uir::UirStructDecl {
            name: pool.intern_str("Old"),
            name_span: span,
            attrs: ryo_core::ast::StructAttrs::default(),
            fields: vec![],
            span,
            source_index: 0,
        });
        builder.finish().with_layout_context(pool)
    }

    let mut context = CompilationContext::new();
    let old_source = context.register_source(PathBuf::from("old.ryo"), "old".into());
    let mut pool = InternPool::new();
    let stale_uir = struct_uir(&mut pool, old_source);
    let current_source = context
        .replace_source(old_source, "current".into())
        .unwrap();
    let mut stale_sink = DiagSink::new();
    let stale_tirs = crate::sema::analyze_with_pool(
        &stale_uir,
        &mut pool,
        &mut stale_sink,
        "old",
        Path::new("old.ryo"),
        &mut context,
    );

    assert!(stale_tirs.is_empty());
    assert!(stale_sink.has_errors());
    assert_eq!(context.declarations().len(), 0);

    let current_uir = struct_uir(&mut pool, current_source);
    let mut current_sink = DiagSink::new();
    crate::sema::analyze_with_pool(
        &current_uir,
        &mut pool,
        &mut current_sink,
        "current",
        Path::new("old.ryo"),
        &mut context,
    );
    assert!(!current_sink.has_errors(), "{current_sink:?}");
    assert_eq!(context.declarations().len(), 1);
}

#[test]
fn historical_nominal_replay_does_not_replace_current_layout() {
    let mut context = CompilationContext::new();
    let carrier_source = context.register_source(PathBuf::from("carrier.ryo"), "carrier".into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let mut pool = InternPool::new();
    let first_uir = mixed_source_uir(&mut pool, carrier_source, payload_source, "int");
    let mut first_sink = DiagSink::new();
    crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");

    let new_payload_source = context
        .replace_source(payload_source, "new payload".into())
        .unwrap();
    let mut second_uir = mixed_source_uir(&mut pool, carrier_source, new_payload_source, "str");
    let carrier_name = pool.intern_str("Carrier");
    let carrier_span = Span::in_source(carrier_source, 0, 10);
    let param_type = ryo_core::uir::TypeExprId::from_raw(second_uir.type_exprs.len() as u32);
    second_uir.type_exprs.push(ryo_core::uir::UirTypeExpr {
        kind: ryo_core::uir::UirTypeExprKind::Name {
            name: carrier_name,
            is_view: false,
        },
        span: carrier_span,
    });
    second_uir.func_bodies[0]
        .params
        .push(ryo_core::uir::UirParam {
            name: pool.intern_str("value"),
            type_expr: param_type,
            mode: ryo_core::tir::ParamMode::Borrow,
            span: carrier_span,
        });
    let second_ids = context
        .semantic_parts()
        .1
        .register_declarations(&second_uir, &pool)
        .unwrap();
    let mut second_sink = DiagSink::new();
    let second_tirs = crate::sema::analyze_with_pool(
        &second_uir,
        &mut pool,
        &mut second_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(!second_sink.has_errors(), "{second_sink:?}");
    let current_carrier = pool.nominal_type(second_ids.structs[1]).unwrap();
    let analyzed = crate::pipeline::BuiltProgram::build(second_tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current artifacts should publish");

    let mut replay_sink = DiagSink::new();
    let replay_tirs = crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut replay_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(
        replay_tirs.is_empty(),
        "historical replay must not emit TIR"
    );

    let diags = replay_sink.into_diags();
    assert!(
        diags
            .iter()
            .any(|diag| diag.code == DiagCode::InternalError),
        "{diags:?}"
    );
    assert!(
        !diags
            .iter()
            .any(|diag| matches!(diag.code, DiagCode::UnknownType | DiagCode::UnknownVariant)),
        "{diags:?}"
    );
    assert_eq!(
        pool.nominal_type(second_ids.structs[1]),
        Some(current_carrier)
    );
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("historical replay must not invalidate current artifacts");
}

#[test]
fn failed_rebuild_leaves_saved_nominal_artifact_unpublishable() {
    let mut context = CompilationContext::new();
    let carrier_source = context.register_source(PathBuf::from("carrier.ryo"), "carrier".into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let mut pool = InternPool::new();
    let mut first_uir = mixed_source_uir(&mut pool, carrier_source, payload_source, "int");
    let carrier_span = Span::in_source(carrier_source, 0, 10);
    let param_type = ryo_core::uir::TypeExprId::from_raw(first_uir.type_exprs.len() as u32);
    first_uir.type_exprs.push(ryo_core::uir::UirTypeExpr {
        kind: ryo_core::uir::UirTypeExprKind::Name {
            name: pool.intern_str("Carrier"),
            is_view: false,
        },
        span: carrier_span,
    });
    first_uir.func_bodies[0]
        .params
        .push(ryo_core::uir::UirParam {
            name: pool.intern_str("value"),
            type_expr: param_type,
            mode: ryo_core::tir::ParamMode::Borrow,
            span: carrier_span,
        });
    let mut first_sink = DiagSink::new();
    let first_tirs = crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");
    let analyzed = crate::pipeline::BuiltProgram::build(first_tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current artifacts should publish before the edit");

    let missing_payload_source = context
        .replace_source(payload_source, "missing payload".into())
        .unwrap();
    let second_uir = mixed_source_uir(&mut pool, carrier_source, missing_payload_source, "Missing");
    let mut second_sink = DiagSink::new();
    crate::sema::analyze_with_pool(
        &second_uir,
        &mut pool,
        &mut second_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(second_sink.has_errors(), "{second_sink:?}");
    let second_diags = second_sink.into_diags();
    assert!(
        second_diags
            .iter()
            .any(|diag| { diag.code == DiagCode::UnknownType && diag.message.contains("Missing") }),
        "{second_diags:?}"
    );

    let error = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect_err("failed rebuild must not leave the old artifact publishable");
    assert!(error.contains("stale nominal declaration"), "{error}");
}

#[test]
fn missing_error_members_keep_declaration_order_after_rebuild() {
    fn assert_declaration_order(diags: &[ryo_core::diag::Diag]) {
        let diag = diags
            .iter()
            .find(|diag| diag.code == DiagCode::NonExhaustiveMatch)
            .expect("missing family members must be diagnosed");
        let first = diag.message.find("F.A").expect("F.A must be listed");
        let second = diag.message.find("F.B").expect("F.B must be listed");
        assert!(first < second, "declaration order changed: {diag:?}");
    }

    let input = "struct Payload:\n\tvalue: int\nerrors F:\n\tA(Payload)\n\tB\n\tC\nfn inspect(value: F):\n\tmatch value:\n\t\tF.C: 0\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let mut pool = InternPool::new();
    let (mut first_uir, mut first_sink) = lower_source_with_pool(&context, source, &mut pool);
    first_uir.struct_decls[0].span = Span::in_source(payload_source, 0, 1);
    crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert_declaration_order(&first_sink.into_diags());

    let new_payload_source = context
        .replace_source(payload_source, "new".into())
        .unwrap();
    let (mut second_uir, mut second_sink) = lower_source_with_pool(&context, source, &mut pool);
    second_uir.struct_decls[0].span = Span::in_source(new_payload_source, 0, 1);
    crate::sema::analyze_with_pool(
        &second_uir,
        &mut pool,
        &mut second_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert_declaration_order(&second_sink.into_diags());
}

#[test]
fn missing_composite_error_members_keep_declaration_order_after_rebuild() {
    fn assert_declaration_order(diags: &[ryo_core::diag::Diag]) {
        let diag = diags
            .iter()
            .find(|diag| diag.code == DiagCode::NonExhaustiveMatch)
            .expect("missing family members must be diagnosed");
        let first = diag.message.find("F.A").expect("F.A must be listed");
        let second = diag.message.find("F.B").expect("F.B must be listed");
        assert!(first < second, "declaration order changed: {diag:?}");
    }

    let input = "struct Payload:\n\tvalue: int\nerrors F:\n\tA(Payload)\n\tB\n\tC\nerror Other\nfn inspect(value: (F | Other)!int):\n\tvalue = value catch:\n\t\tF.C: 0\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let mut pool = InternPool::new();
    let (mut first_uir, mut first_sink) = lower_source_with_pool(&context, source, &mut pool);
    first_uir.struct_decls[0].span = Span::in_source(payload_source, 0, 1);
    crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert_declaration_order(&first_sink.into_diags());

    let new_payload_source = context
        .replace_source(payload_source, "new".into())
        .unwrap();
    let (mut second_uir, mut second_sink) = lower_source_with_pool(&context, source, &mut pool);
    second_uir.struct_decls[0].span = Span::in_source(new_payload_source, 0, 1);
    crate::sema::analyze_with_pool(
        &second_uir,
        &mut pool,
        &mut second_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert_declaration_order(&second_sink.into_diags());
}

#[test]
fn rebuilt_member_order_uses_uir_declaration_order() {
    let input = "errors F:\n\tA\n\tB\n\tC\nfn inspect(value: F):\n\tmatch value:\n\t\tF.C: 0\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (first_uir, mut first_sink) = lower_source_with_pool(&context, source, &mut pool);
    crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let new_a_source = context.register_source(PathBuf::from("a.ryo"), "new A".into());
    let mut second_uir = first_uir.clone();
    second_uir.error_families[0].span = Span::in_source(new_a_source, 0, 1);
    second_uir.error_decls[0].span = Span::in_source(new_a_source, 0, 1);
    let mut second_sink = DiagSink::new();
    crate::sema::analyze_with_pool(
        &second_uir,
        &mut pool,
        &mut second_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );

    let diag = second_sink
        .into_diags()
        .into_iter()
        .find(|diag| diag.code == DiagCode::NonExhaustiveMatch)
        .expect("missing members must be diagnosed");
    let first = diag.message.find("F.A").expect("F.A must be listed");
    let second = diag.message.find("F.B").expect("F.B must be listed");
    assert!(first < second, "{diag:?}");
}

#[test]
fn reordered_storage_uses_source_indices_for_diagnostics() {
    let input = "errors F:\n\tA\n\tB\n\tC\nfn inspect(value: F):\n\tmatch value:\n\t\tF.C: 0\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (mut uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
    uir.error_decls.swap(0, 1);
    uir.error_decls[0].source_index = 1;
    uir.error_decls[1].source_index = 0;
    uir.error_decls[2].source_index = 2;
    crate::sema::analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );

    let diag = sink
        .into_diags()
        .into_iter()
        .find(|diag| diag.code == DiagCode::NonExhaustiveMatch)
        .expect("missing members must be diagnosed");
    let first = diag.message.find("F.A").expect("F.A must be listed");
    let second = diag.message.find("F.B").expect("F.B must be listed");
    assert!(first < second, "{diag:?}");
}

#[test]
fn reordered_family_members_use_member_slots_for_diagnostics() {
    let input = "errors F:\n\tA\n\tB\n\tC\nfn inspect(value: F):\n\tmatch value:\n\t\tF.C: 0\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (mut uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
    uir.error_decls.swap(0, 1);
    crate::sema::analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );

    let diag = sink
        .into_diags()
        .into_iter()
        .find(|diag| diag.code == DiagCode::NonExhaustiveMatch)
        .expect("missing members must be diagnosed");
    let first = diag.message.find("F.A").expect("F.A must be listed");
    let second = diag.message.find("F.B").expect("F.B must be listed");
    assert!(first < second, "{diag:?}");
}

#[test]
fn stale_function_source_blocks_nominal_mutation() {
    let mut context = CompilationContext::new();
    let function_source = context.register_source(PathBuf::from("function.ryo"), "function".into());
    let carrier_source = context.register_source(PathBuf::from("carrier.ryo"), "carrier".into());
    let payload_source = context.register_source(PathBuf::from("payload.ryo"), "payload".into());
    let other_payload_source =
        context.register_source(PathBuf::from("other.ryo"), "other payload".into());
    let mut pool = InternPool::new();
    let first_uir = mixed_source_uir(&mut pool, carrier_source, payload_source, "int");
    let first_ids = context
        .semantic_parts()
        .1
        .register_declarations(&first_uir, &pool)
        .unwrap();
    let mut first_sink = DiagSink::new();
    let first_tirs = crate::sema::analyze_with_pool(
        &first_uir,
        &mut pool,
        &mut first_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");
    let old_carrier = pool.nominal_type(first_ids.structs[1]).unwrap();
    let analyzed = crate::pipeline::BuiltProgram::build(first_tirs, &pool)
        .analyze(&pool, &mut DiagSink::new())
        .expect("current artifacts should analyze");
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("current artifacts should publish");
    context
        .replace_source(function_source, "retired".into())
        .unwrap();
    let mut second_uir = mixed_source_uir(&mut pool, carrier_source, other_payload_source, "str");
    second_uir.func_bodies[0].span = Span::in_source(function_source, 0, 10);
    let mut second_sink = DiagSink::new();

    let second_tirs = crate::sema::analyze_with_pool(
        &second_uir,
        &mut pool,
        &mut second_sink,
        "mixed",
        Path::new("carrier.ryo"),
        &mut context,
    );

    assert!(second_tirs.is_empty());
    assert!(second_sink.has_errors());
    assert_eq!(pool.nominal_type(first_ids.structs[1]), Some(old_carrier));
    let _ready = analyzed
        .require_backend_transition_with_pool(&context, &pool)
        .expect("rejected stale input must not invalidate the saved artifact");
}

#[test]
fn composite_family_snapshots_survive_equal_flattened_members() {
    let input = "errors F:\n\tA\nerror B\nfn choose() -> (F | F.A | B)!int:\n\treturn 1\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let mut pool = InternPool::new();
    let (uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(declare_and_define(&mut sema));
    let family = sema.declaration_ids.error_families[0];
    let family_name = sema.uir.error_families[0].name;
    let first_member_name = sema.pool.find_str("F.A").unwrap();
    let second_member_name = sema.pool.find_str("B").unwrap();
    let first_member = sema.error_types[&first_member_name];
    let second_member = sema.error_types[&second_member_name];
    let return_expr = sema.uir.func_bodies[0].return_type.unwrap();

    let first_union = sema.resolve_type_expr(return_expr, false);
    let first_set = sema.pool.error_union_view(first_union).error_set;
    let first_revision = sema.pool.nominal_type(family).unwrap();
    assert_eq!(
        sema.pool.error_family_dependencies(first_set),
        &[ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: first_revision,
            members: vec![first_member],
        }]
    );

    let revised = sema.pool.error_family(family, &[second_member]);
    sema.error_family_types.insert(family_name, revised);
    sema.type_expr_cache = None;
    let second_union = sema.resolve_type_expr(return_expr, false);
    let second_set = sema.pool.error_union_view(second_union).error_set;

    assert_eq!(
        sema.pool.error_set_view(first_set).members,
        [first_member, second_member]
    );
    assert_eq!(
        sema.pool.error_set_view(second_set).members,
        [first_member, second_member]
    );
    assert_ne!(first_set, second_set);
    assert_eq!(
        sema.pool.error_family_dependencies(first_set),
        &[ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: first_revision,
            members: vec![first_member],
        }]
    );
    assert_eq!(
        sema.pool.error_family_dependencies(second_set),
        &[ryo_core::types::ErrorFamilyDependency {
            declaration: family,
            revision: revised,
            members: vec![second_member],
        }]
    );
}

#[test]
fn composite_dependency_uses_selected_family_declaration() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let family_name = pool.intern_str("F");
    let member_name = pool.intern_str("A");
    let qualified_name = pool.intern_str("F.A");
    let other_name = pool.intern_str("B");
    let int_name = pool.intern_str("int");
    let mut builder = ryo_core::uir::UirBuilder::new();
    let family_expr = builder.type_name(family_name, false, Span::EMPTY);
    let other_expr = builder.type_name(other_name, false, Span::EMPTY);
    let int_expr = builder.type_name(int_name, false, Span::EMPTY);
    let return_expr =
        builder.type_error_union(&[family_expr, other_expr], int_expr, false, Span::EMPTY);
    for index in 0..2 {
        builder.add_error_family_decl(ryo_core::uir::UirErrorFamilyDecl {
            name: family_name,
            name_span: Span::EMPTY,
            member_names: if index == 0 {
                Vec::new()
            } else {
                vec![member_name]
            },
            members: if index == 0 {
                Vec::new()
            } else {
                vec![qualified_name]
            },
            visibility: ryo_core::ast::DeclVisibility::Module,
            span: Span::EMPTY,
            source_index: index,
        });
    }
    for (index, name, family) in [
        (
            2,
            qualified_name,
            Some(ryo_core::uir::UirErrorMemberLink {
                family: 1,
                member: 0,
            }),
        ),
        (3, other_name, None),
    ] {
        builder.add_error_decl(ryo_core::uir::UirErrorDecl {
            name,
            family,
            payload: ryo_core::uir::UirEnumVariant {
                name,
                name_span: Span::EMPTY,
                kind: ryo_core::types::VariantKind::Unit,
                fields: Vec::new(),
                span: Span::EMPTY,
            },
            span: Span::EMPTY,
            source_index: index,
        });
    }
    builder.add_function(
        pool.intern_str("choose"),
        Vec::new(),
        Some(return_expr),
        &[],
        Span::EMPTY,
    );
    let uir = builder.finish().with_layout_context(&pool);
    let mut sink = DiagSink::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(declare_and_define(&mut sema));

    let union = sema.resolve_type_expr(return_expr, false);
    let error_set = sema.pool.error_union_view(union).error_set;
    let dependencies = sema.pool.error_family_dependencies(error_set);

    assert_eq!(dependencies.len(), 1, "{dependencies:?}");
    assert_eq!(
        dependencies[0].declaration,
        sema.declaration_ids.error_families[1]
    );
}

#[test]
fn family_with_no_accepted_members_fails_without_panicking() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let family_name = pool.intern_str("F");
    let short_name = pool.intern_str("A");
    let qualified_name = pool.intern_str("F.A");
    let mut builder = ryo_core::uir::UirBuilder::new();
    builder.add_error_family_decl(ryo_core::uir::UirErrorFamilyDecl {
        name: family_name,
        name_span: Span::EMPTY,
        member_names: vec![short_name],
        members: vec![qualified_name],
        visibility: ryo_core::ast::DeclVisibility::Module,
        span: Span::EMPTY,
        source_index: 1,
    });
    builder.add_struct_decl(ryo_core::uir::UirStructDecl {
        name: qualified_name,
        name_span: Span::EMPTY,
        attrs: ryo_core::ast::StructAttrs::default(),
        fields: Vec::new(),
        span: Span::EMPTY,
        source_index: 0,
    });
    builder.add_error_decl(ryo_core::uir::UirErrorDecl {
        name: qualified_name,
        family: Some(ryo_core::uir::UirErrorMemberLink {
            family: 0,
            member: 0,
        }),
        payload: ryo_core::uir::UirEnumVariant {
            name: qualified_name,
            name_span: Span::EMPTY,
            kind: ryo_core::types::VariantKind::Unit,
            fields: Vec::new(),
            span: Span::EMPTY,
        },
        span: Span::EMPTY,
        source_index: 2,
    });
    let uir = builder.finish().with_layout_context(&pool);
    let mut sink = DiagSink::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("test.ryo"),
        &mut context,
    );
    let family = sema.declaration_ids.error_families[0];
    let mut resolver = NominalResolver::new(&mut sema);
    resolver.declare_all();
    assert!(
        resolver.accepted_family_members[0].is_empty(),
        "{:?}",
        resolver.accepted_family_members
    );
    resolver.define_all();

    assert_eq!(resolver.state(family), Some(DefState::Failed));
}

fn lower_source_with_context(
    context: &mut CompilationContext,
    source_id: SourceId,
) -> (Uir, DiagSink) {
    let (program, parse_diags) = {
        let (source, pool) = context.source_and_pool_mut(source_id).unwrap();
        crate::parse::parse_source_with_source(source, pool).expect("parse")
    };
    assert!(parse_diags.is_empty());
    let mut sink = DiagSink::new();
    let uir = astgen::generate(&program, context.pool_mut(), &mut sink);
    (uir, sink)
}

#[test]
fn source_revisions_share_only_the_context_owned_pool() {
    let first_input = "struct Box:\n\tvalue: int\nfn main():\n\treturn\n";
    let second_input = "struct Box:\n\tvalue: str\nfn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let old_source = context.register_source(PathBuf::from("test.ryo"), first_input.into());
    let (first_uir, mut first_sink) = lower_source_with_context(&mut context, old_source);
    let first_ids = context.register_declarations(&first_uir).unwrap();
    let first_identity = context.pool().identity();
    let first_report = crate::sema::analyze_buffered_report(
        &first_uir,
        &mut first_sink,
        first_input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");
    assert_eq!(first_report.tirs.len(), 1);
    let old_decl = first_ids.structs[0];
    let old_type = context.pool().nominal_type(old_decl).unwrap();

    let new_source = context
        .replace_source(old_source, second_input.into())
        .unwrap();
    let (second_uir, mut second_sink) = lower_source_with_context(&mut context, new_source);
    let second_ids = context.register_declarations(&second_uir).unwrap();
    let second_report = crate::sema::analyze_buffered_report(
        &second_uir,
        &mut second_sink,
        second_input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!second_sink.has_errors(), "{second_sink:?}");
    assert_eq!(second_report.tirs.len(), 1);
    let new_decl = second_ids.structs[0];
    let new_type = context.pool().nominal_type(new_decl).unwrap();

    assert_eq!(context.pool().identity(), first_identity);
    assert_ne!(old_decl, new_decl);
    assert_ne!(old_type, new_type);
    assert_eq!(context.pool().nominal_declaration(old_type), Some(old_decl));
    assert_eq!(context.pool().nominal_declaration(new_type), Some(new_decl));
}
