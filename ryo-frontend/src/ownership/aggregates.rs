//! M9 struct ownership helpers — split from `walk.rs`; M11 adds
//! enum variant construction, whose payload consumption mirrors the
//! `StructLit` rules below.
//!
//! A struct value is ONE `Owner`: a whole-struct move moves every
//! field at once, so the lattice shape is unchanged from `str`/`bytes`.
//! M11 extends the same whole-value model to enums: an enum value is
//! ONE `Owner`, and an `EnumLit` consumes each needs-drop payload arg
//! like a `StructLit` consumes its fields — no new sidecar kinds. What
//! structs add is field-level rules:
//!
//! * a `StructLit` consumes each needs-drop field value under the
//!   normal rules (`Person{name=s}` MOVES `s`);
//! * a needs-drop field read in a borrow position (a borrow-mode call
//!   argument) borrows the ROOT owner for the call's duration, keyed
//!   on the root so a same-call move of the struct is E0031;
//! * a needs-drop field read in a consuming position (var-decl init,
//!   assign RHS, return, move-mode argument) is `MoveOutOfField` —
//!   fields move only together with the whole struct;
//! * a `FieldAssign` reads its root (liveness) and, when the field
//!   type needs-drop, schedules the old field value's free via
//!   `field_free_on_reassign`.

use super::FlowRegions;
use super::{
    Owner, OwnerState, Ownership, Walk, check_source_projected, consume_for_assignment,
    consumed_binding_name, needs_tracking,
};
use ryo_core::diag::{Diag, DiagCode, DiagSink};
use ryo_core::flow::ValueId;
use ryo_core::ownership::FunctionSidecar;
use ryo_core::tir::{Span, TirData, TirTag};
use ryo_core::types::{InternPool, StringId, TypeKind};

/// The root owner a `FieldAccess` chain reads from (G2): the chain's
/// step's `read` fact names the ROOT place — Flow resolved the chain
/// at build — so the root owner is `underlying_owner` of the chain
/// inst itself. Kept as a named helper so call sites read correctly;
/// `regions` is unused (payload-free resolution).
pub(crate) fn struct_root(own: &Ownership, _tir: &FlowRegions, r: ValueId) -> Option<Owner> {
    Some(own.underlying_owner(r))
}

/// The binding name at the base of a `FieldAccess` chain, for
/// diagnostics (`p` for `p.name.first`). `None` when the chain is
/// rooted in an anonymous value.
pub(crate) fn struct_base_name(regions: &FlowRegions, mut r: ValueId) -> Option<StringId> {
    loop {
        if let Some(index) = r.as_param_index() {
            return Some(regions.params()[index as usize].name);
        }
        match regions.inst(r).data {
            TirData::FieldAccess { object, .. } => r = object,
            TirData::Var(id) => return Some(regions.binding_name(id)),
            _ => return None,
        }
    }
}

/// Field-index path from the struct root down to the field a
/// `FieldAccess` chain targets: `p.a.b` → `[a, b]`. `None` when `r`
/// is not a `FieldAccess` chain. The path identifies one field's
/// storage within the root, so a freeze check can tell `p.a = x`
/// (threatens slices of `p.a` only) apart from a sibling-field
/// reassign.
pub(crate) fn field_path_of(regions: &FlowRegions, mut r: ValueId) -> Option<Vec<u32>> {
    let mut path = Vec::new();
    loop {
        if r.is_param() {
            path.reverse();
            return Some(path);
        }
        match regions.inst(r).data {
            TirData::FieldAccess {
                object,
                field_index,
            } => {
                path.push(field_index);
                r = object;
            }
            TirData::Var(_) => {
                path.reverse();
                return Some(path);
            }
            _ => return None,
        }
    }
}

/// Consume each needs-drop field value of a `StructLit` under the
/// normal rules: a bound source moves (`Person{name=s}` invalidates
/// `s`), a fresh temp is stamped `Moved` so the anon-temp free pass
/// leaves it to the whole-struct free. A field value that is itself a
/// needs-drop `FieldAccess` trips the `MoveOutOfField` guard inside
/// `consume_underlying`. Copy-typed field regions just evaluate.
/// `lit` is the `StructLit` instruction, recorded as the consume site.
pub(crate) fn consume_struct_lit_fields(
    regions: &FlowRegions,
    flow: &ryo_core::flow::Flow,
    pool: &InternPool,
    own: &mut Ownership,
    sink: &mut DiagSink,
    lit: ValueId,
) {
    let view = regions.struct_lit_view(lit);
    for (_, value) in view.fields() {
        if !needs_tracking(regions.ty(value), pool) {
            continue;
        }
        let span = regions.span(value);
        let consumed_name = consumed_binding_name(regions, value);
        // P2 freeze (final spec §3.2): the consume moves the owner.
        check_source_projected(
            regions,
            flow,
            pool,
            own,
            sink,
            own.underlying_owner(value),
            span,
            "move",
            consumed_name,
        );
        consume_for_assignment(regions, pool, own, sink, value, span, consumed_name, lit);
    }
}

/// `process_step`'s `EnumLit` arm (M11). Whole-value model: an enum
/// value is ONE `Owner`, exactly like a struct — this mirrors the
/// `StructLit` step. The payload arg steps already ran (block iteration
/// order); only the fresh-owner seeding and the per-payload consume
/// remain. A Copy enum skips the lattice entirely.
pub(crate) fn analyze_enum_lit(
    w: &mut Walk<'_>,
    own: &mut Ownership,
    sink: &mut DiagSink,
    lit: ValueId,
) {
    if needs_tracking(w.regions.inst(lit).ty, w.pool) {
        let owner = own.owner_of_inst(lit);
        own.states.insert(owner, OwnerState::Valid);
        own.temp_owners.insert(owner);
    }
    consume_enum_lit_fields(w.regions, w.flow, w.pool, own, sink, lit);
}

/// Consume each needs-drop payload arg of an `EnumLit` (M11) under the
/// normal rules, mirroring [`consume_struct_lit_fields`]: a bound
/// source moves (`Opt.Some(s)` invalidates `s`), a fresh temp is
/// stamped `Moved` so the anon-temp free pass leaves it to the
/// whole-enum free. A needs-drop payload arg that is itself a
/// needs-drop `FieldAccess` trips the `MoveOutOfField` guard inside
/// `consume_underlying`, exactly like a struct field value. Copy-typed
/// payload args just evaluate. `lit` is the `EnumLit` instruction,
/// recorded as the consume site.
pub(crate) fn consume_enum_lit_fields(
    regions: &FlowRegions,
    flow: &ryo_core::flow::Flow,
    pool: &InternPool,
    own: &mut Ownership,
    sink: &mut DiagSink,
    lit: ValueId,
) {
    for (_, value) in regions.enum_lit_view(lit).fields() {
        if !needs_tracking(regions.ty(value), pool) {
            continue;
        }
        let span = regions.span(value);
        let consumed_name = consumed_binding_name(regions, value);
        // P2 freeze (final spec §3.2): the consume moves the owner.
        check_source_projected(
            regions,
            flow,
            pool,
            own,
            sink,
            own.underlying_owner(value),
            span,
            "move",
            consumed_name,
        );
        consume_for_assignment(regions, pool, own, sink, value, span, consumed_name, lit);
    }
}

/// Consuming-context field read guard (M9): a needs-drop field read in
/// a consuming position (var-decl init, assign RHS, return, move-mode
/// call argument) cannot move — the field's value leaves through the
/// whole struct only. Emits `MoveOutOfField` and returns `true` when
/// `access` is such a read; `false` for Copy-typed fields (no
/// ownership effect) and non-field operands. Copy-typed field reads
/// return `false` so the caller's normal consume path no-ops on them.
pub(crate) fn check_field_move_out(
    regions: &FlowRegions,
    pool: &InternPool,
    sink: &mut DiagSink,
    access: ValueId,
    span: Span,
) -> bool {
    if access.is_param() {
        return false;
    }
    if regions.inst(access).tag != TirTag::FieldAccess
        || !needs_tracking(regions.inst(access).ty, pool)
    {
        return false;
    }
    let TirData::FieldAccess {
        object,
        field_index,
    } = regions.inst(access).data
    else {
        unreachable!("FieldAccess must carry TirData::FieldAccess");
    };
    let obj_ty = regions.ty(object);
    // Sema guarantees the object is a struct or enum-shaped aggregate;
    // match owner tokens use the same field-access convention for enums,
    // declared errors, error sets, and compiler-dispatched error unions.
    let obj_kind = pool.kind(obj_ty);
    if matches!(
        obj_kind,
        TypeKind::Enum | TypeKind::DeclaredError | TypeKind::ErrorSet | TypeKind::ErrorUnion
    ) {
        // The wire's field_index is variant-relative and the access
        // site carries no variant — the payload shape cannot be named
        // the way the struct arm names `field_name`.
        let enum_display = pool.display(obj_ty);
        sink.emit(Diag::error(
            span,
            DiagCode::MoveOutOfField,
            format!(
                "cannot move a payload field out of `{enum_display}`; \
                 match on the value and bind the field, or move the whole value"
            ),
        ));
        return true;
    }
    if !matches!(obj_kind, TypeKind::Struct | TypeKind::AnonStruct) {
        return false;
    }
    let sview = pool.struct_view(obj_ty);
    let field = sview.fields[field_index as usize];
    let field_name = pool.str(field.name);
    // `display` renders the bare name for named structs and the full
    // shape (`(int, str)`, `{q: int, r: int}`) for anonymous ones —
    // `sview.name` is the empty sentinel for anon shapes.
    let struct_display = pool.display(obj_ty);
    let base = struct_base_name(regions, object);
    let borrow_form = match base {
        Some(name) => format!("f({}.{field_name})", pool.str(name)),
        None => format!("f(x.{field_name})"),
    };
    sink.emit(Diag::error(
        span,
        DiagCode::MoveOutOfField,
        format!(
            "cannot move field `{field_name}` out of `{struct_display}`; \
             borrow it (`{borrow_form}`) or move the whole struct"
        ),
    ));
    true
}

/// Destructuring assignment (M10): `(a, _) = rhs` / `{q, r} = rhs` —
/// the one place fields move out of a struct. The rhs operand steps
/// already ran; the rhs struct owner is consumed here (a whole-struct
/// move: no partial-move state survives it), and each bound field
/// registers as a FRESH owner keyed on the `FieldAccess` token sema
/// emitted immediately before the `Destructure` instruction
/// (`ValueTable::destructure_bound_owner_refs`) — those refs are never
/// evaluated by codegen; they exist purely so the moved-out fields have
/// independent owner identities for the last-use / dead-store /
/// branch-divergence free passes, which lower through the binding's
/// slot at codegen (the binding-path redirect).
///
/// Wildcard fields are CODEGEN's jurisdiction — destroyed inline at
/// the copy-out, never tracked here — and no whole-struct Free is
/// scheduled for the shell: consuming the rhs owner stamps it `Moved`,
/// which every free pass skips. Copy-typed bindings need no owner.
pub(crate) fn analyze_destructure(
    w: &mut Walk<'_>,
    own: &mut Ownership,
    sink: &mut DiagSink,
    sidecar: &mut FunctionSidecar,
    stmt: ValueId,
) {
    let flow = w.flow;
    let view = w.regions.destructure_view(stmt);
    let rhs = view.rhs;
    let rhs_ty = w.regions.ty(rhs);
    if needs_tracking(rhs_ty, w.pool) {
        let span = w.regions.span(stmt);
        let consumed_name = consumed_binding_name(w.regions, rhs);
        // P2 freeze (final spec §3.2): the consume moves the owner.
        check_source_projected(
            w.regions,
            flow,
            w.pool,
            own,
            sink,
            own.underlying_owner(rhs),
            span,
            "move",
            consumed_name,
        );
        consume_for_assignment(w.regions, w.pool, own, sink, rhs, span, consumed_name, stmt);
    }

    let owners = w.regions.destructure_bound_owner_refs(stmt);
    let owner_places = w.flow.token_places(stmt);
    debug_assert_eq!(
        owners.len(),
        view.fields.iter().filter(|f| f.bind.is_some()).count(),
        "one owner token per bound field"
    );
    let mut owner_idx = 0;
    for field in &view.fields {
        if field.bind.is_none() {
            continue;
        }
        let _owner_ref = owners[owner_idx];
        let owner_place = owner_places[owner_idx];
        owner_idx += 1;
        if !needs_tracking(field.ty, w.pool) {
            continue;
        }
        // The token place identifies the binding and owns the moved field.
        let owner = Owner(owner_place);
        own.states.insert(owner, OwnerState::Valid);
    }
    let _ = sidecar;
}
