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
    let mut sema = Sema::new(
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
    let mut first_sema = Sema::new(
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
    let mut second_sema = Sema::new(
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
    crate::sema::analyze(
        &uir,
        &mut pool,
        &mut first_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let first_diags = first_sink.into_diags();
    let first_view_count = first_diags
        .iter()
        .filter(|diag| diag.code == DiagCode::ViewFieldType)
        .count();
    let first_eq_count = first_diags
        .iter()
        .filter(|diag| diag.code == DiagCode::DeriveFieldNotEq)
        .count();
    assert!(first_view_count > 0, "{first_diags:?}");
    assert_eq!(first_eq_count, 1, "{first_diags:?}");

    let mut replay_sink = DiagSink::new();
    crate::sema::analyze(
        &uir,
        &mut pool,
        &mut replay_sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );
    let replay_diags = replay_sink.into_diags();
    let replay_view_count = replay_diags
        .iter()
        .filter(|diag| diag.code == DiagCode::ViewFieldType)
        .count();
    let replay_eq_count = replay_diags
        .iter()
        .filter(|diag| diag.code == DiagCode::DeriveFieldNotEq)
        .count();

    assert_eq!(replay_view_count, first_view_count, "{replay_diags:?}");
    assert_eq!(replay_eq_count, first_eq_count, "{replay_diags:?}");
}

#[test]
fn resolver_storage_is_bounded_by_current_revision() {
    let mut context = CompilationContext::new();
    let mut source =
        context.register_source(PathBuf::from("test.ryo"), "fn main():\n\treturn\n".into());
    for _ in 0..8 {
        let input = "fn main():\n\treturn\n";
        source = context.replace_source(source, input.into()).unwrap();
        let mut pool = InternPool::new();
        let (uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
        crate::sema::analyze(
            &uir,
            &mut pool,
            &mut sink,
            input,
            Path::new("test.ryo"),
            &mut context,
        );
        assert!(!sink.has_errors(), "{sink:?}");
    }
    let input = "struct Point:\n\tvalue: int\nfn main():\n\treturn\n";
    source = context.replace_source(source, input.into()).unwrap();
    let mut pool = InternPool::new();
    let (uir, mut sink) = lower_source_with_pool(&context, source, &mut pool);
    let mut sema = Sema::new(
        &uir,
        &mut pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        &mut context,
    );

    assert_eq!(sema.context.declarations().len(), 10);
    let resolver = NominalResolver::new(&mut sema);

    assert_eq!(resolver.by_id.len(), 2);
    assert_eq!(resolver.states.len(), 2);
}
