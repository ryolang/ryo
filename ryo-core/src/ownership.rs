mod version;

use crate::declaration::DeclId;
use crate::flow::ValueId;
use crate::flow::{DropOp, DropPosition};
use crate::tir::Span;
use crate::types::StringId;
use std::collections::HashMap;

/// One scheduled promotion-buffer free. When a borrowed (non-inout)
/// `str`/`bytes` param is used as a view base, codegen promotes the
/// callee's inline copy to heap and records the result in a scratch
/// slot keyed by `base`; codegen emits a flag-conditional
/// `ryo_str_free(ptr, cap)` from that slot at the given position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromoFree {
    pub position: DropPosition,
    pub base: ValueId,
    pub span: Span,
}

/// One ownership transfer recorded by Flow analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StorageTransfer {
    pub source: crate::flow::PlaceId,
    pub target: ValueId,
    pub site: ValueId,
}

/// Per-declaration ownership artifacts produced alongside diagnostics.
/// Consumers select entries through `Tir::decl`; TIR order, not map
/// iteration order, determines diagnostics and emission order.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct OwnershipSidecar {
    functions: HashMap<DeclId, FunctionSidecar>,
}

impl OwnershipSidecar {
    pub fn insert(&mut self, decl: DeclId, cleanup: FunctionSidecar) -> Result<(), String> {
        match self.functions.entry(decl) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                Err(format!("duplicate cleanup artifact for {:?}", entry.key()))
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(cleanup);
                Ok(())
            }
        }
    }

    pub fn function(&self, decl: DeclId) -> Option<&FunctionSidecar> {
        self.functions.get(&decl)
    }

    pub fn function_mut(&mut self, decl: DeclId) -> Option<&mut FunctionSidecar> {
        self.functions.get_mut(&decl)
    }

    pub fn len(&self) -> usize {
        self.functions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }
}

/// Per-function ownership metadata. Owns the four ValueId-keyed maps
/// that codegen consults during lowering. Created fresh by the
/// ownership pass (`ryo-frontend`'s `check`, one per body, in order)
/// and inserted under its declaration in the parent [`OwnershipSidecar`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSidecar {
    content_stamp: Option<u64>,
    flow_identity: Option<crate::artifact::ArtifactId>,
    /// Compatibility name for diagnostics; declaration identity keys the artifact.
    pub name: StringId,
    /// Explicit destruction operations, positioned on the Flow IR's
    /// execution paths. Codegen consumes them mechanically at the
    /// given positions — conditionality is expressed by block
    /// membership (an arm-only drop lives in the arm's blocks), never
    /// by a branch-gating predicate.
    pub drops: Vec<DropOp>,
    /// Moves into bindings, aggregates, call arguments, and return values.
    pub transfers: Vec<StorageTransfer>,
    /// Reassignment Frees. Dense side table indexed by the `Assign`
    /// instruction's `ValueId::index()` (slot 0 unused — refs are
    /// 1-based), sized to the owning function's Flow value arena length.
    /// `Some(target)` at slot `r` means: the buffer of `target` must be
    /// freed *before* the new fat-pointer triple is stored into the
    /// binding's `FatLocals`. Keys are always real instruction refs
    /// (never param sentinels); `target` itself may be a param sentinel
    /// ref for `inout` params.
    pub free_on_reassign: Vec<Option<ValueId>>,
    /// The lexical binding each `Assign` targets, recorded by the
    /// ownership walk. Dense side table indexed by the `Assign`
    /// instruction's `ValueId::index()`, sized like `free_on_reassign`.
    /// `Some(decl)` at slot `r` means: the name the `Assign` at `r`
    /// stores into resolved to the binding declared by `decl` — a
    /// `VarDecl` instruction's `ValueId`, or a param's virtual ref
    /// (`ValueId::param`) for param bindings. The free-scheduling passes
    /// use it to group reassignments by BINDING rather than by name:
    /// one name can denote several bindings (an explicit `mut` shadow or
    /// sibling-scope declarations), and name-grouped suppression lets a
    /// shadow binding's reassigns interfere with the outer binding's
    /// cleanup (a same-name reassign anchored after an outer owner's
    /// last use suppresses the outer owner's Free — leaking the outer
    /// buffer on paths where the outer reassign never ran).
    pub assign_binding: Vec<Option<ValueId>>,
    /// In-place concat selections (consuming-concat optimization).
    /// Dense side table indexed by the `Assign` instruction's
    /// `ValueId::index()`, sized like `free_on_reassign`. `Some(concat)`
    /// at slot `r` means: the Assign's value is the StrConcat/
    /// BytesConcat `concat` whose lhs is a plain local binding that
    /// dies exactly at this reassign (Valid owner, no live views — the
    /// same facts `free_on_reassign` already proves), so codegen may
    /// append the rhs onto the lhs buffer in place instead of
    /// allocating. The old buffer is CONSUMED, not orphaned: codegen
    /// must skip the `free_on_reassign` free for this Assign.
    pub consumed_concat_lhs: Vec<Option<ValueId>>,
    /// Field-reassignment Frees (M9). Dense side table indexed by the
    /// `FieldAssign`/`CompoundFieldAssign` instruction's
    /// `ValueId::index()`, sized like `free_on_reassign`. `Some(target)`
    /// at slot `r` means: the field designated by the `target`
    /// `FieldAccess` chain holds a needs-drop value that must be freed
    /// *before* the new value is stored into it. Codegen
    /// walks the chain to compute the old field's address.
    pub field_free_on_reassign: Vec<Option<ValueId>>,
    /// ALL scheduled destruction travels through this one DropOp list
    /// (the unified cleanup schedule): `AfterStep`/`BeforeStep`/`PreTerminator` anchors plus
    /// `BlockStart` drops — match-arm-start payload destruction (one
    /// entry per consuming arm, target = the scrutinee) and conditional
    /// dead drops of pre-branch buffers (one entry per untouched arm
    /// block, target = the pre-branch owner), both fired by codegen at
    /// the start of the named Flow block. Promotion-buffer releases retain
    /// allocation-site identities and use the same resolved firing maps.
    pub promotion_frees: Vec<PromoFree>,
    /// Promotion-buffer allocations: one entry per promo
    /// candidate, anchored at the view-creating step — codegen's
    /// promote-on-view writes the flag-guarded conditional heap triple
    /// there. The validator pairs each allocation with the base's
    /// releases (`promotion_frees`): the promoted copy is a DISTINCT
    /// identity from the borrowed original.
    pub promo_allocs: Vec<PromoFree>,
    /// Cleanup-validation result for this body. The frontend fills it
    /// in debug builds; `None` in release builds means validation did
    /// not run. See [`ValidationSummary`].
    pub validation: Option<ValidationSummary>,
}

/// Validation availability and result are separate from proof counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationOutcome {
    NotRun,
    Skipped,
    Incomplete,
    Complete,
    Invalid,
}

/// Debug tally of the whole cleanup validator (see the
/// `ryo-frontend` `ownership::cleanup_validation` module): what each check
/// examined and what it could NOT prove. Every check's verdict is
/// PROVEN VALID / PROVEN INVALID / NOT PROVED; the not-proved counts
/// are the conservative corners made visible — a body that skipped
/// nothing reports zeros, never "complete" by omission.
///
/// Propagated on the check path: `ryo-frontend`'s debug-only validator
/// fills one summary per body into `FunctionSidecar::validation`, so
/// the consumer (`ownership::check`'s caller — tests, tooling, the
/// driver) inspects the counts deterministically. `None` there means
/// validation did not run (release builds), which must never be
/// labeled "fully validated".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ValidationSummary {
    /// A required cleanup position did not resolve to this Flow body.
    pub invalid: bool,
    /// False when validation was unavailable or required path checks were skipped.
    pub required_checks_ran: bool,
    /// Drop/promo-free positions examined for resolution.
    pub positions: usize,
    /// Positions resolving `FireVerdict::NonExact` (the resolver's
    /// unresolvable-loop fallback): NOT PROVED, counted here.
    pub positions_not_proved: usize,
    /// (event, event) pairs the double-discharge check examined at its
    /// provability gate (both ends reachable, after the designed-dedup
    /// exemptions).
    pub pairs_examined: usize,
    /// Pairs containing a NON-exact event — the resolver's
    /// unresolvable-loop fallback (`FireVerdict::NonExact`): NOT PROVED,
    /// counted here.
    pub pairs_not_proved: usize,
    /// Obligation points the coverage must-analysis examined.
    pub obligations: usize,
    /// Obligations whose covering event is NON-exact — NOT PROVED,
    /// counted here.
    pub obligations_not_proved: usize,
    /// Obligation points EXCLUDED because they live in blocks
    /// unreachable from the entry — a separate category from unknown
    /// proof: unreachable code creates no obligation.
    pub obligations_unreachable: usize,
    /// Events excluded from the path checks because their block is
    /// unreachable from the entry (never fire; no false pair/obligations).
    pub events_unreachable: usize,
    /// Promotion allocation/release pairings examined.
    pub promo_pairings: usize,
    /// Promotion pairings whose coverage rested on a NON-exact event or
    /// obligation point — NOT PROVED, counted here.
    pub promo_pairings_not_proved: usize,
    /// Reassignment displacements examined: a Mutate hazard whose store
    /// names no displacement release is a PROVEN INVALID leak of the old
    /// generation.
    pub displacements: usize,
    /// (release, view-final-use) reachability checks performed.
    pub view_checks: usize,
    /// View-protection checks that could not be proved — the view's
    /// final use did not resolve to a point, or the release position is
    /// NON-exact (an estimated lower bound cannot prove a hazard) — NOT
    /// PROVED, counted.
    pub views_not_proved: usize,
    /// View checks EXCLUDED because the view use or the release sits in
    /// a block unreachable from the entry — no obligation created.
    pub views_unreachable: usize,
}

impl ValidationSummary {
    /// The proof-completeness predicate: every check that ran PROVED
    /// out — zero NOT PROVED anywhere. Unreachable exclusions do not
    /// count against completeness (they create no obligations). A
    /// supported-but-unproved shape makes this false; intentionally
    /// unsupported internal shapes are documented in the validator's
    /// module header and must surface as NOT PROVED (never Proven), so
    /// they keep this predicate honest.
    pub fn proof_complete(&self) -> bool {
        !self.invalid
            && self.required_checks_ran
            && self.positions_not_proved == 0
            && self.pairs_not_proved == 0
            && self.obligations_not_proved == 0
            && self.promo_pairings_not_proved == 0
            && self.views_not_proved == 0
    }
}

impl FunctionSidecar {
    pub fn validation_outcome(&self) -> ValidationOutcome {
        match self.validation {
            None => ValidationOutcome::NotRun,
            Some(summary) if summary.invalid => ValidationOutcome::Invalid,
            Some(summary) if !summary.required_checks_ran => ValidationOutcome::Skipped,
            Some(summary) if summary.proof_complete() => ValidationOutcome::Complete,
            Some(_) => ValidationOutcome::Incomplete,
        }
    }

    /// Bind an empty cleanup artifact to its exact execution representation.
    pub fn for_flow(tir: &crate::tir::Tir, flow: &crate::flow::Flow) -> Result<Self, String> {
        flow.require_body(tir)?;
        let mut result = Self::new(tir.name, tir.instructions.len());
        result.flow_identity = Some(flow.identity());
        Ok(result)
    }

    pub fn for_analysis(
        flow: &crate::flow::Flow,
        pool: &crate::types::InternPool,
    ) -> Result<Self, String> {
        flow.require_analysis(pool)?;
        let mut result = Self::new(flow.values().name(), flow.values().len());
        result.flow_identity = Some(flow.identity());
        Ok(result)
    }

    /// Check Flow-only compatibility before any cleanup indices are consumed.
    pub fn require_analysis(
        &self,
        flow: &crate::flow::Flow,
        pool: &crate::types::InternPool,
    ) -> Result<(), String> {
        flow.require_analysis(pool)?;
        self.require_unchanged()?;
        if self.flow_identity != Some(flow.identity()) {
            return Err("cleanup belongs to a different Flow version".into());
        }
        let arena_len = flow.values().len();
        if self.free_on_reassign.len() != arena_len
            || self.assign_binding.len() != arena_len
            || self.consumed_concat_lhs.len() != arena_len
            || self.field_free_on_reassign.len() != arena_len
        {
            return Err("cleanup dense tables belong to a different value arena".into());
        }
        Ok(())
    }

    /// Check representation compatibility before any cleanup indices are consumed.
    pub fn require_flow(
        &self,
        tir: &crate::tir::Tir,
        flow: &crate::flow::Flow,
    ) -> Result<(), String> {
        flow.require_body(tir)?;
        self.require_unchanged()?;
        if self.flow_identity != Some(flow.identity()) {
            return Err("cleanup belongs to a different Flow version".into());
        }
        Ok(())
    }

    /// Empty sidecar for the function named `name`, with the dense
    /// `ValueId`-indexed tables sized to the function's TIR arena
    /// length (`tir.instructions.len()`). `Default` is deliberately
    /// not derived: every artifact needs its compatibility name and
    /// exact TIR arena length.
    pub fn new(name: StringId, arena_len: usize) -> Self {
        FunctionSidecar {
            content_stamp: None,
            flow_identity: None,
            name,
            drops: Vec::new(),
            transfers: Vec::new(),
            free_on_reassign: vec![None; arena_len],
            assign_binding: vec![None; arena_len],
            consumed_concat_lhs: vec![None; arena_len],
            field_free_on_reassign: vec![None; arena_len],
            promotion_frees: Vec::new(),
            promo_allocs: Vec::new(),
            validation: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declaration::DeclId;

    #[test]
    fn duplicate_declaration_does_not_replace_cleanup() {
        let decl = DeclId::synthetic(0);
        let first_name = StringId::from_raw(1);
        let replacement_name = StringId::from_raw(2);
        let mut sidecar = OwnershipSidecar::default();

        let error = sidecar
            .insert(decl, FunctionSidecar::new(first_name, 2))
            .and_then(|_| sidecar.insert(decl, FunctionSidecar::new(replacement_name, 3)));

        assert!(error.is_err());
        assert_eq!(
            sidecar.function(decl).map(|entry| entry.name),
            Some(first_name)
        );
        assert_eq!(sidecar.len(), 1);
    }

    #[test]
    fn same_named_declarations_have_independent_cleanup() {
        let first = DeclId::synthetic(0);
        let second = DeclId::synthetic(1);
        let name = StringId::from_raw(1);
        let mut sidecar = OwnershipSidecar::default();
        sidecar
            .insert(first, FunctionSidecar::new(name, 2))
            .expect("keyed cleanup operation must succeed");
        sidecar
            .insert(second, FunctionSidecar::new(name, 3))
            .expect("keyed cleanup operation must succeed");

        assert_eq!(
            sidecar
                .function(first)
                .expect("keyed cleanup operation must succeed")
                .free_on_reassign
                .len(),
            2
        );
        assert_eq!(
            sidecar
                .function(second)
                .expect("keyed cleanup operation must succeed")
                .free_on_reassign
                .len(),
            3
        );
        assert_eq!(sidecar.len(), 2);
    }

    #[test]
    fn same_local_index_in_different_contexts_does_not_alias() {
        let first = DeclId::from_raw_parts(1, 0);
        let second = DeclId::from_raw_parts(2, 0);
        let name = StringId::from_raw(1);
        let mut sidecar = OwnershipSidecar::default();
        sidecar
            .insert(first, FunctionSidecar::new(name, 2))
            .expect("keyed cleanup operation must succeed");
        sidecar
            .insert(second, FunctionSidecar::new(name, 3))
            .expect("keyed cleanup operation must succeed");

        assert_eq!(
            sidecar
                .function(first)
                .expect("keyed cleanup operation must succeed")
                .free_on_reassign
                .len(),
            2
        );
        assert_eq!(
            sidecar
                .function(second)
                .expect("keyed cleanup operation must succeed")
                .free_on_reassign
                .len(),
            3
        );
        assert_eq!(sidecar.len(), 2);
    }
}
