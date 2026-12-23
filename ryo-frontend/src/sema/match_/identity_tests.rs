use super::super::preparation::SemaPreparation;
use super::*;
use ryo_core::compilation::CompilationContext;
use ryo_core::declaration::DeclId;
use ryo_core::diag::DiagSink;
use ryo_core::types::{EnumVariantDef, InternPool};
use ryo_core::uir::{Span, UirBuilder};
use std::path::Path;

fn unit_error(pool: &mut InternPool, decl: DeclId, name: StringId) -> TypeId {
    let id = pool.declare_error(decl, name);
    pool.define_error(
        id,
        EnumVariantDef {
            name,
            kind: VariantKind::Unit,
            fields: vec![],
        },
    )
}

#[test]
fn same_named_error_members_resolve_by_type_identity() {
    let mut pool = InternPool::new();
    let mut builder = UirBuilder::new();
    builder.add_function(pool.intern_str("main"), vec![], None, &[], Span::EMPTY);
    let uir = builder.finish().with_layout_context(&pool);
    let mut sink = DiagSink::new();
    let mut context = CompilationContext::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("<test>"),
        &mut context,
    );
    let name = sema.pool.intern_str("Failure");
    let first = unit_error(sema.pool, DeclId::synthetic(0), name);
    let second = unit_error(sema.pool, DeclId::synthetic(1), name);
    let error_set = sema.pool.error_set(&[first, second]);
    sema.error_types.insert(name, second);
    let mut analysis = MatchArmAnalysis {
        span: Span::EMPTY,
        body_span: Span::EMPTY,
        discriminant: None,
        pattern_text: "Failure".into(),
        bindings: Vec::new(),
        anon_literals: Vec::new(),
        had_error: false,
    };

    resolve_variant(
        &mut sema,
        error_set,
        Some(name),
        name,
        None,
        &mut analysis,
        false,
        false,
    );

    assert!(!analysis.had_error, "{:?}", sema.sink);
    assert_eq!(analysis.discriminant, Some(Discriminant::Variant(1)));

    let mut bare = MatchArmAnalysis {
        span: Span::EMPTY,
        body_span: Span::EMPTY,
        discriminant: None,
        pattern_text: "Failure".into(),
        bindings: Vec::new(),
        anon_literals: Vec::new(),
        had_error: false,
    };
    resolve_variant(
        &mut sema, error_set, None, name, None, &mut bare, false, false,
    );

    assert!(!bare.had_error, "{:?}", sema.sink);
    assert_eq!(bare.discriminant, Some(Discriminant::Variant(1)));
}
