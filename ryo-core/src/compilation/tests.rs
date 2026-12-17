use super::CompilationContext;
use crate::declaration::DeclarationError;
use crate::source::SourceError;
use crate::span::Span;
use crate::types::InternPool;
use crate::uir::UirBuilder;
use std::path::PathBuf;

#[test]
fn context_retains_pool_across_source_revisions() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "first".into());
    let (identity, name) = {
        let pool = context.pool_mut();
        (pool.identity(), pool.intern_str("main"))
    };

    context.replace_source(source, "second".into()).unwrap();

    let pool = context.pool();
    assert_eq!(pool.identity(), identity);
    assert_eq!(pool.str(name), "main");
}

#[test]
fn with_pool_preserves_the_producer_identity() {
    let mut pool = InternPool::new();
    let identity = pool.identity();
    let name = pool.intern_str("parsed");

    let context = CompilationContext::with_pool(pool);

    assert_eq!(context.pool().identity(), identity);
    assert_eq!(context.pool().str(name), "parsed");
}

#[test]
fn source_and_pool_mut_rejects_a_foreign_source_without_mutation() {
    let mut context = CompilationContext::new();
    let mut foreign = CompilationContext::new();
    let foreign_source = foreign.register_source(PathBuf::from("foreign.ryo"), "foreign".into());
    let before = context.pool().string_count();

    let result = context.source_and_pool_mut(foreign_source);

    assert!(matches!(result, Err(SourceError::WrongContext { .. })));
    assert_eq!(context.pool().string_count(), before);
}

#[test]
fn semantic_split_registers_against_the_owned_pool() {
    let mut context = CompilationContext::new();
    let source =
        context.register_source(PathBuf::from("main.ryo"), "fn main():\n\treturn\n".into());
    let span = Span::in_source(source, 0, 4);
    let uir = {
        let pool = context.pool_mut();
        let mut builder = UirBuilder::new();
        builder.add_function(pool.intern_str("main"), vec![], None, &[], span);
        builder.finish().with_layout_context(pool)
    };
    let (pool, mut declarations) = context.semantic_parts();
    let registration = declarations.register_declarations(&uir, pool).unwrap();
    let id = registration.functions[0];
    assert_eq!(declarations.declarations().name(id).unwrap(), "main");
    let registered = declarations.declarations().len();

    let mut conflicting = uir.clone();
    conflicting.func_bodies[0].name = pool.intern_str("other");
    let result = declarations.register_declarations(&conflicting, pool);

    assert!(matches!(
        result,
        Err(DeclarationError::ConflictingRegistration { .. })
    ));
    assert_eq!(declarations.declarations().len(), registered);
    assert_eq!(
        declarations
            .register_declarations(&uir, pool)
            .unwrap()
            .functions,
        registration.functions
    );
}
