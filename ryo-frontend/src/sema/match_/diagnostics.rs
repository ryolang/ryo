use super::{Coverage, Sema};
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::types::{StringId, TypeKind};
use ryo_core::uir::Span;

/// E0129: coverage is incomplete and no `_:` arm exists. The message
/// lists the missing variants by name in declaration order (bool: the
/// missing `true`/`false`; int/str/anon: the kind name); the help note
/// teaches the wildcard arm. Anchored on the match expression; enum
/// scrutinees get a secondary underline on the scrutinee.
pub(super) fn emit_non_exhaustive(
    sema: &mut Sema<'_>,
    scrutinee_ty: ryo_core::types::TypeId,
    coverage: &Coverage,
    match_span: Span,
    scrutinee_span: Span,
) {
    let mut diag = match coverage {
        Coverage::Enum { bits, total } => {
            let error_pattern = matches!(
                sema.pool.kind(scrutinee_ty),
                TypeKind::DeclaredError | TypeKind::ErrorSet
            );
            let variant_names: Vec<StringId> = if error_pattern {
                sema.pool
                    .error_set_view(scrutinee_ty)
                    .members
                    .into_iter()
                    .map(|member| sema.pool.enum_view(member).name())
                    .collect()
            } else {
                sema.pool
                    .enum_view(scrutinee_ty)
                    .variants()
                    .map(|variant| variant.name)
                    .collect()
            };
            let mut missing: Vec<(usize, StringId)> = bits
                .missing(*total)
                .into_iter()
                .map(|i| (i, variant_names[i]))
                .collect();
            if error_pattern {
                let mut ranks = std::collections::HashMap::new();
                for (index, declaration) in sema.uir.error_decls.iter().enumerate() {
                    let member = sema.declaration_ids.errors[index];
                    if let Some(ty) = sema.pool.nominal_type(member) {
                        let member_order = declaration
                            .family
                            .map_or(index, |link| link.member as usize);
                        ranks
                            .entry(ty)
                            .or_insert((declaration.source_index as usize, member_order));
                    }
                }
                let members = sema.pool.error_set_view(scrutinee_ty).members;
                missing.sort_by_key(|&(index, _)| {
                    ranks
                        .get(&members[index])
                        .copied()
                        .unwrap_or((usize::MAX, usize::MAX))
                });
            }
            let names: Vec<String> = missing
                .into_iter()
                .map(|(_, name)| format!("'{}'", sema.pool.str(name)))
                .collect();
            let (noun, verb) = if names.len() == 1 {
                ("variant", "is")
            } else {
                ("variants", "are")
            };
            let note = if error_pattern {
                format!(
                    "the scrutinee is error set '{}' here",
                    sema.pool.display(scrutinee_ty)
                )
            } else {
                let ename = sema.pool.str(sema.pool.enum_view(scrutinee_ty).name());
                format!("the scrutinee is enum '{ename}' here")
            };
            Diag::error(
                match_span,
                DiagCode::NonExhaustiveMatch,
                format!(
                    "non-exhaustive match — {noun} {} {verb} not covered",
                    names.join(", "),
                ),
            )
            .with_note(Some(scrutinee_span), note)
        }
        Coverage::Bool(seen) => {
            let mut names = Vec::new();
            if seen & 1 == 0 {
                names.push("'true'");
            }
            if seen & 2 == 0 {
                names.push("'false'");
            }
            let verb = if names.len() == 1 { "is" } else { "are" };
            Diag::error(
                match_span,
                DiagCode::NonExhaustiveMatch,
                format!(
                    "non-exhaustive match — {} {verb} not covered",
                    names.join(", ")
                ),
            )
        }
        Coverage::Int(_) => Diag::error(
            match_span,
            DiagCode::NonExhaustiveMatch,
            "non-exhaustive match on 'int' — literal arms cannot cover every integer value",
        ),
        Coverage::Str(_) => Diag::error(
            match_span,
            DiagCode::NonExhaustiveMatch,
            "non-exhaustive match on 'str' — literal arms cannot cover every string value",
        ),
        Coverage::Struct => Diag::error(
            match_span,
            DiagCode::NonExhaustiveMatch,
            format!(
                "non-exhaustive match on '{}' — struct patterns cannot cover every value",
                sema.pool.display(scrutinee_ty),
            ),
        ),
    };
    diag = diag.with_help("add a `_:` arm");
    sema.sink.emit(diag);
}
