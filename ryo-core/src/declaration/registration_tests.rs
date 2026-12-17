use super::{DeclId, DeclarationError, DeclarationKind};
use crate::ast::DeclVisibility;
use crate::compilation::CompilationContext;
use crate::extra::ExtraRange;
use crate::source::SourceId;
use crate::span::Span;
use crate::types::{InternPool, VariantKind};
use crate::uir::{
    FuncBody, Uir, UirBuilder, UirEnumVariant, UirErrorDecl, UirErrorFamilyDecl, UirErrorMemberLink,
};
use std::path::PathBuf;

fn register_declarations(
    context: &mut CompilationContext,
    uir: &Uir,
    pool: &InternPool,
) -> Result<crate::compilation::DeclarationRegistration, DeclarationError> {
    let (_owned_pool, mut declarations) = context.semantic_parts();
    declarations.register_declarations(uir, pool)
}

fn function(pool: &mut InternPool, name: &str, source: SourceId, start: usize) -> FuncBody {
    FuncBody {
        name: pool.intern_str(name),
        params: vec![],
        return_type: None,
        body: ExtraRange { offset: 0, len: 0 },
        span: Span::in_source(source, start, start + 4),
    }
}

fn register_functions(
    context: &mut CompilationContext,
    uir: &Uir,
    pool: &InternPool,
) -> Result<Vec<DeclId>, DeclarationError> {
    register_declarations(context, uir, pool).map(|registration| registration.ids.functions)
}

fn family_uir(pool: &mut InternPool, source: SourceId) -> Uir {
    let span = Span::in_source(source, 10, 14);
    let mut builder = UirBuilder::new();
    builder.add_error_family_decl(UirErrorFamilyDecl {
        name: pool.intern_str("Family"),
        name_span: span,
        member_names: vec![pool.intern_str("Failed")],
        members: vec![pool.intern_str("Family.Failed")],
        visibility: DeclVisibility::Module,
        span,
        source_index: 0,
    });
    builder.add_error_decl(UirErrorDecl {
        name: pool.intern_str("Family.Failed"),
        family: Some(UirErrorMemberLink {
            family: 0,
            member: 0,
        }),
        payload: UirEnumVariant {
            name: pool.intern_str("Family.Failed"),
            name_span: span,
            kind: VariantKind::Unit,
            fields: vec![],
            span,
        },
        span,
        source_index: 1,
    });
    builder.finish().with_layout_context(pool)
}

#[test]
fn foreign_function_prepending_preserves_sourced_identities() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "original".into());
    let mut pool = InternPool::new();
    let mut original = Uir::new().with_layout_context(&pool);
    original
        .func_bodies
        .push(function(&mut pool, "first", source, 10));
    original
        .func_bodies
        .push(function(&mut pool, "second", source, 20));
    let first = register_functions(&mut context, &original, &pool).unwrap();
    let foreign = context.register_source(PathBuf::from("foreign.ryo"), "foreign".into());
    let mut revised = Uir::new().with_layout_context(&pool);
    revised
        .func_bodies
        .push(function(&mut pool, "foreign", foreign, 5));
    revised
        .func_bodies
        .extend(original.func_bodies.iter().cloned());

    let second = register_functions(&mut context, &revised, &pool).unwrap();

    assert_eq!(&second[1..], first);
    assert_eq!(second[0].index(), 2);
    assert_eq!(context.declarations().len(), 3);
}

#[test]
fn conflicting_spans_within_one_batch_roll_back() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "source".into());
    let mut pool = InternPool::new();
    let mut uir = Uir::new().with_layout_context(&pool);
    uir.func_bodies
        .push(function(&mut pool, "first", source, 10));
    uir.func_bodies
        .push(function(&mut pool, "second", source, 10));

    let result = register_functions(&mut context, &uir, &pool);

    assert!(matches!(
        result,
        Err(DeclarationError::ConflictingRegistration {
            kind: DeclarationKind::Function,
            uir_index: 1,
        })
    ));
    assert!(context.declarations().is_empty());
}

#[test]
fn repeated_committed_key_in_one_batch_is_rejected() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "source".into());
    let mut pool = InternPool::new();
    let mut original = Uir::new().with_layout_context(&pool);
    original
        .func_bodies
        .push(function(&mut pool, "first", source, 10));
    let first = register_functions(&mut context, &original, &pool).unwrap();
    let mut repeated = Uir::new().with_layout_context(&pool);
    repeated.func_bodies.push(original.func_bodies[0].clone());
    repeated.func_bodies.push(original.func_bodies[0].clone());

    let result = register_functions(&mut context, &repeated, &pool);

    assert!(matches!(
        result,
        Err(DeclarationError::ConflictingRegistration {
            kind: DeclarationKind::Function,
            uir_index: 1,
        })
    ));
    assert_eq!(context.declarations().len(), 1);
    assert_eq!(
        register_functions(&mut context, &original, &pool).unwrap(),
        first
    );
}

#[test]
fn foreign_family_prepending_preserves_nominal_identities() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
    let foreign = context.register_source(PathBuf::from("foreign.ryo"), "foreign".into());
    let mut pool = InternPool::new();
    let original = family_uir(&mut pool, source);
    let first = register_declarations(&mut context, &original, &pool).unwrap();
    let mut revised = original.clone();
    let mut foreign_family = original.error_families[0].clone();
    foreign_family.span.source = foreign;
    revised.error_families.insert(0, foreign_family);
    let mut foreign_error = original.error_decls[0].clone();
    foreign_error.span.source = foreign;
    revised.error_decls[0].family.as_mut().unwrap().family = 1;
    revised.error_decls.insert(0, foreign_error);

    let second = register_declarations(&mut context, &revised, &pool).unwrap();

    assert_eq!(second.error_families[1], first.error_families[0]);
    assert_eq!(second.errors[1], first.errors[0]);
    assert_ne!(second.error_families[0], first.error_families[0]);
    assert_ne!(second.errors[0], first.errors[0]);
    assert_eq!(context.declarations().len(), 4);
}

#[test]
fn family_fingerprint_ignores_error_declaration_order() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
    let mut pool = InternPool::new();
    let mut original = family_uir(&mut pool, source);
    original.error_families[0]
        .member_names
        .push(pool.intern_str("Other"));
    original.error_families[0]
        .members
        .push(pool.intern_str("Family.Other"));
    let mut other = original.error_decls[0].clone();
    other.name = pool.intern_str("Family.Other");
    other.family.as_mut().unwrap().member = 1;
    other.payload.name = other.name;
    other.span = Span::in_source(source, 20, 24);
    original.error_decls.push(other);
    let first = register_declarations(&mut context, &original, &pool).unwrap();
    let mut reversed = original.clone();
    reversed.error_decls.reverse();

    let second = register_declarations(&mut context, &reversed, &pool).unwrap();

    assert_eq!(second.error_families, first.error_families);
    assert_eq!(second.errors[0], first.errors[1]);
    assert_eq!(second.errors[1], first.errors[0]);
    assert_eq!(context.declarations().len(), 3);
}

#[test]
fn replacing_linked_member_with_another_declaration_conflicts() {
    let mut context = CompilationContext::new();
    let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
    let other = context.register_source(PathBuf::from("other.ryo"), "other".into());
    let mut pool = InternPool::new();
    let original = family_uir(&mut pool, source);
    register_declarations(&mut context, &original, &pool).unwrap();
    let mut replaced = original.clone();
    replaced.error_decls[0].span = Span::in_source(other, 50, 54);

    let result = register_declarations(&mut context, &replaced, &pool);

    assert!(matches!(
        result,
        Err(DeclarationError::ConflictingRegistration {
            kind: DeclarationKind::ErrorFamily,
            uir_index: 0,
        })
    ));
}

#[test]
fn direct_registration_rejects_invalid_annotation_names_without_mutation() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let invalid_text = pool.intern_bytes(&[0xff]);
    let int = pool.intern_str("int");
    let field = pool.intern_str("field");
    let mut builder = UirBuilder::new();
    let param_type = builder.type_name(int, false, Span::EMPTY);
    let local_type = builder.type_name(int, false, Span::EMPTY);
    let return_type = builder.type_name(int, false, Span::EMPTY);
    let field_type = builder.type_name(int, false, Span::EMPTY);
    let anon_type = builder.type_anon(&[(field, field_type)], Span::EMPTY);
    let initializer = builder.int_literal(1, Span::EMPTY);
    let local = builder.var_decl(
        pool.intern_str("local"),
        false,
        Some(local_type),
        initializer,
        Span::EMPTY,
    );
    builder.add_function(
        pool.intern_str("main"),
        vec![
            crate::uir::UirParam {
                name: pool.intern_str("param"),
                type_expr: param_type,
                mode: crate::tir::ParamMode::Borrow,
                span: Span::EMPTY,
            },
            crate::uir::UirParam {
                name: pool.intern_str("anon"),
                type_expr: anon_type,
                mode: crate::tir::ParamMode::Borrow,
                span: Span::EMPTY,
            },
        ],
        Some(return_type),
        &[local],
        Span::EMPTY,
    );
    let valid = builder.finish().with_layout_context(&pool);

    for type_expr in [param_type, local_type, return_type] {
        let mut invalid = valid.clone();
        invalid.type_exprs[type_expr.index()].kind = crate::uir::UirTypeExprKind::Name {
            name: invalid_text,
            is_view: false,
        };
        assert!(matches!(
            register_declarations(&mut context, &invalid, &pool),
            Err(DeclarationError::InvalidUir(_))
        ));
        assert!(context.declarations().is_empty());
    }
    for name in [invalid_text, crate::types::StringId::from_raw(u32::MAX)] {
        let mut invalid = valid.clone();
        invalid.type_field_lists[0].0 = name;
        assert!(matches!(
            register_declarations(&mut context, &invalid, &pool),
            Err(DeclarationError::InvalidUir(_))
        ));
        assert!(context.declarations().is_empty());
    }

    let registered = register_declarations(&mut context, &valid, &pool).unwrap();
    assert_eq!(registered.functions.len(), 1);
}

#[test]
fn invalid_nominal_name_does_not_reserve_declaration_storage() {
    let mut context = CompilationContext::new();
    let mut pool = InternPool::new();
    let invalid_name = pool.intern_bytes(&[0xff]);
    let int = pool.intern_str("int");
    let mut builder = UirBuilder::new();
    let field_type = builder.type_name(int, false, Span::EMPTY);
    builder.add_struct_decl(crate::uir::UirStructDecl {
        name: invalid_name,
        name_span: Span::EMPTY,
        attrs: crate::ast::StructAttrs::default(),
        fields: vec![crate::uir::UirStructField {
            name: pool.intern_str("value"),
            type_expr: field_type,
            span: Span::EMPTY,
        }],
        span: Span::EMPTY,
        source_index: 0,
    });
    let uir = builder.finish().with_layout_context(&pool);

    let result = register_declarations(&mut context, &uir, &pool);

    assert!(matches!(result, Err(DeclarationError::InvalidName { .. })));
    let table = context.declarations();
    assert!(table.is_empty());
    assert_eq!(table.declarations.capacity(), 0);
    assert_eq!(table.names.capacity(), 0);
    assert_eq!(table.name_bytes.capacity(), 0);
    assert_eq!(table.by_registration_key.capacity(), 0);
}
