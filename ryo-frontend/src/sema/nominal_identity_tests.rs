use super::preparation::SemaPreparation;
use super::*;
use crate::astgen;
use ryo_core::source::SourceId;
use std::path::PathBuf;

fn lower_source(context: &mut CompilationContext, source_id: SourceId) -> (Uir, DiagSink) {
    let (program, parse_diags) = {
        let (source, pool) = context.source_and_pool_mut(source_id).unwrap();
        crate::parse::parse_source_with_source(source, pool).expect("parse")
    };
    assert!(parse_diags.is_empty());
    let mut sink = DiagSink::new();
    let uir = astgen::generate(&program, context.pool_mut(), &mut sink);
    (uir, sink)
}

fn nominal_source(ty: &str) -> String {
    format!(
        "struct Point:\n\tvalue: {ty}\nenum Choice:\n\tValue({ty})\nerror Failure(value: {ty})\nfn make(value: {ty}) -> Point:\n\treturn Point{{value=value}}\nfn main():\n\treturn\n"
    )
}

#[test]
fn same_uir_replay_preserves_ids_and_layouts() {
    let input = nominal_source("int");
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.clone());
    let (uir, mut first_sink) = lower_source(&mut context, source);
    let first_ids = context.register_declarations(&uir).unwrap();
    let first_tirs = analyze(
        &uir,
        &mut first_sink,
        &input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");
    let first_struct = context.pool().nominal_type(first_ids.structs[0]).unwrap();
    let first_enum = context.pool().nominal_type(first_ids.enums[0]).unwrap();
    let first_error = context.pool().nominal_type(first_ids.errors[0]).unwrap();

    let mut replay_sink = DiagSink::new();
    let replay_tirs = analyze(
        &uir,
        &mut replay_sink,
        &input,
        Path::new("test.ryo"),
        &mut context,
    );
    let replay_ids = context.register_declarations(&uir).unwrap();

    assert!(!replay_sink.has_errors(), "{replay_sink:?}");
    assert_eq!(first_ids, replay_ids);
    assert_eq!(first_tirs.len(), replay_tirs.len());
    assert_eq!(
        context.pool().nominal_type(replay_ids.structs[0]),
        Some(first_struct)
    );
    assert_eq!(
        context.pool().nominal_type(replay_ids.enums[0]),
        Some(first_enum)
    );
    assert_eq!(
        context.pool().nominal_type(replay_ids.errors[0]),
        Some(first_error)
    );
}

#[test]
fn source_revision_allocates_new_nominal_types_and_layouts() {
    let first_input = nominal_source("int");
    let second_input = nominal_source("str");
    let mut context = CompilationContext::new();
    let old_source = context.register_source(PathBuf::from("test.ryo"), first_input.clone());
    let (first_uir, mut first_sink) = lower_source(&mut context, old_source);
    let first_ids = context.register_declarations(&first_uir).unwrap();
    analyze(
        &first_uir,
        &mut first_sink,
        &first_input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!first_sink.has_errors(), "{first_sink:?}");
    let old_struct = context.pool().nominal_type(first_ids.structs[0]).unwrap();
    let old_enum = context.pool().nominal_type(first_ids.enums[0]).unwrap();
    let old_error = context.pool().nominal_type(first_ids.errors[0]).unwrap();

    let new_source = context
        .replace_source(old_source, second_input.clone())
        .unwrap();
    let (second_uir, mut second_sink) = lower_source(&mut context, new_source);
    let second_ids = context.register_declarations(&second_uir).unwrap();
    let second_tirs = analyze(
        &second_uir,
        &mut second_sink,
        &second_input,
        Path::new("test.ryo"),
        &mut context,
    );
    assert!(!second_sink.has_errors(), "{second_sink:?}");
    let new_struct = context.pool().nominal_type(second_ids.structs[0]).unwrap();
    let new_enum = context.pool().nominal_type(second_ids.enums[0]).unwrap();
    let new_error = context.pool().nominal_type(second_ids.errors[0]).unwrap();

    assert_ne!(old_struct, new_struct);
    assert_ne!(old_enum, new_enum);
    assert_ne!(old_error, new_error);
    assert_eq!(
        context.pool().struct_view(old_struct).fields[0].ty,
        context.pool().int()
    );
    assert_eq!(
        context.pool().struct_view(new_struct).fields[0].ty,
        context.pool().str_()
    );
    assert_eq!(
        context
            .pool()
            .enum_view(new_enum)
            .variants()
            .next()
            .unwrap()
            .fields[0]
            .ty,
        context.pool().str_()
    );
    assert_eq!(
        context
            .pool()
            .enum_view(new_error)
            .variants()
            .next()
            .unwrap()
            .fields[0]
            .ty,
        context.pool().str_()
    );
    let make = context.pool().find_str("make").unwrap();
    let make_tir = second_tirs.iter().find(|tir| tir.name == make).unwrap();
    assert_eq!(make_tir.return_type, new_struct);
}

#[test]
fn utf8_error_registration_is_lazy_and_idempotent() {
    let input = "fn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let (uir, mut sink) = lower_source(&mut context, source);
    let (pool, declarations) = context.semantic_parts();
    let mut sema = SemaPreparation::from_declaration_context(
        &uir,
        pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        declarations,
    )
    .prepare()
    .expect("preparation");
    assert_eq!(sema.context.declarations().len(), 1);

    let first_type = resolution::utf8_error(&mut sema);
    let first_decl = sema.context.register_utf8_error().unwrap();
    let second_type = resolution::utf8_error(&mut sema);
    let second_decl = sema.context.register_utf8_error().unwrap();

    assert_eq!(first_decl, second_decl);
    assert_eq!(first_type, second_type);
    assert_eq!(sema.pool.nominal_type(first_decl), Some(first_type));
    assert_eq!(sema.context.declarations().len(), 2);
    assert!(!sema.sink.has_errors(), "{:?}", sema.sink);
    drop(sema);

    let mut replay_sink = DiagSink::new();
    let (pool, declarations) = context.semantic_parts();
    let mut replay = SemaPreparation::from_declaration_context(
        &uir,
        pool,
        &mut replay_sink,
        input,
        Path::new("test.ryo"),
        declarations,
    );
    let replay_type = resolution::utf8_error(&mut replay);

    assert_eq!(replay_type, first_type);
    assert_eq!(replay.context.declarations().len(), 2);
    assert!(!replay.sink.has_errors(), "{:?}", replay.sink);
}

#[test]
fn utf8_error_union_rejects_registration_recovery_sentinel() {
    let input = "fn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let (uir, mut sink) = lower_source(&mut context, source);
    let (pool, declarations) = context.semantic_parts();
    let mut sema = SemaPreparation::from_declaration_context(
        &uir,
        pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        declarations,
    );
    let name = sema.type_names.utf8_error;
    let error = sema.pool.error_type();
    sema.error_types.insert(name, error);

    assert_eq!(crate::sema::builtins::utf8_error_union(&mut sema), None);
}

#[test]
fn incomplete_nominal_field_annotation_emits_diagnostic_without_panic() {
    let input = "struct Point:\n\tvalue: int\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let span = ryo_core::uir::Span::in_source(source, 0, input.len());
    let mut builder = ryo_core::uir::UirBuilder::new();
    builder.add_struct_decl(ryo_core::uir::UirStructDecl {
        name: context.pool_mut().intern_str("Point"),
        name_span: span,
        attrs: ryo_core::ast::StructAttrs::default(),
        fields: vec![ryo_core::uir::UirStructField {
            name: context.pool_mut().intern_str("value"),
            type_expr: ryo_core::uir::TypeExprId::from_raw(99),
            span,
        }],
        span,
        source_index: 0,
    });
    let uir = builder.finish().with_layout_context(context.pool());
    let mut sink = DiagSink::new();

    analyze(&uir, &mut sink, input, Path::new("test.ryo"), &mut context);

    let diags = sink.into_diags();
    assert!(
        diags.iter().any(|diag| {
            diag.code == DiagCode::InternalError
                && diag.message == "invalid UIR: invalid type-expression handle 99"
        }),
        "{diags:?}"
    );
}

#[test]
fn inferred_body_mapping_ignores_nominal_declaration_ids() {
    let input = "error Failure\nfn inferred(flag: bool) -> !int:\n\tif flag:\n\t\treturn Failure\n\treturn 1\nfn main():\n\treturn\n";
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("test.ryo"), input.into());
    let (uir, mut sink) = lower_source(&mut context, source);
    let (pool, declarations) = context.semantic_parts();
    let mut sema = SemaPreparation::from_declaration_context(
        &uir,
        pool,
        &mut sink,
        input,
        Path::new("test.ryo"),
        declarations,
    );
    sema.resolve_signatures();

    for (index, &decl) in sema.declaration_ids.functions.iter().enumerate() {
        assert_eq!(sema.body_index(decl), index);
    }
    let inferred_name = sema.pool.find_str("inferred").unwrap();
    let inferred_decl = sema.name_to_decl[&inferred_name];
    assert!(error_inference::is_inferred(&sema, inferred_decl));
}
