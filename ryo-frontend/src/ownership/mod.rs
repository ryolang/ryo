//! Ownership pass — validates move safety on per-`ValueId` lattice.
//!
//! Runs between sema and codegen. Walks each verified Flow body, tracking
//! ownership state for every Move-typed `ValueId`. Catches use-after-move,
//! moves out of borrowed parameters, and returns of borrowed values.
//! M8.4 adds slice-projection tracking (final spec §3.2/§3.3): bound
//! `strview` views register against their root owner (P3), an owner with
//! a live projection is frozen against moves and mutation (P2),
//! projections end at their last use (P4), destruction defers to the
//! last projection use (P5), and views cannot escape (E1/E2). Emits
//! diagnostics into the shared `DiagSink` and emits cleanup operations
//! without reading executable operations from TIR.
//!
//! ## State lattice
//!
//! Flow places identify bindings and produced values. The current-owner
//! table maps each binding place to the value that occupies its storage.
//! Anonymous owning values use their producing Flow places.
//! Names remain diagnostic labels.
//!
//! ## Mojo reference
//!
//! See `docs/dev/pl_references/mojo.md`.

use ryo_core::diag::DiagSink;
#[cfg(test)]
use ryo_core::diag::{Diag, DiagCode};
#[cfg(all(test, debug_assertions))]
use ryo_core::flow::DropPosition;
use ryo_core::flow::ValueId;
use ryo_core::flow::{Analysis, BlockId, DropOp, Flow, PlaceId};

mod diag_fmt;
pub(crate) use diag_fmt::*;
mod dominance;
pub(crate) use dominance::*;
mod dead_stores;
pub(crate) use dead_stores::*;
mod cleanup;
pub(crate) use cleanup::*;
mod materialization;
pub(crate) use materialization::*;
mod regions;
pub(crate) use regions::*;
mod loops;
pub(crate) use loops::*;
mod match_;
pub(crate) use match_::*;
mod merge;
pub(crate) use merge::*;
mod aggregates;
pub(crate) use aggregates::*;
mod transfers;
pub(crate) use transfers::*;
mod exit_frees;
use exit_frees::{
    anchored_after, binding_value_maps, canonicalize_current_home_releases,
    convert_honored_reseat_drops, schedule_return_epilogue_frees, schedule_unchanged_reseat_frees,
    suppress_redundant_exit_frees,
};
#[cfg(debug_assertions)]
mod cleanup_validation;
mod views;
pub(crate) use views::*;
mod walk;
pub(crate) use walk::*;
#[cfg(test)]
pub(crate) use walk::{BORROW_OPERAND_VISITS, SAVED_READ_SCANNED_STEPS};

use hashbrown::{HashMap, HashSet};
pub use ryo_core::ownership::{FunctionSidecar, OwnershipSidecar, PromoFree};
#[cfg(test)]
use ryo_core::tir::TirRef;
use ryo_core::tir::{ParamMode, Span, Tir, TirTag};
use ryo_core::types::{InternPool, StringId, TypeId};
use std::collections::BTreeSet;

// ---------- Classification ----------

/// True for types whose values transfer ownership on `=` and must be
/// tracked through the function body: `str` and `bytes` (M8.4.2), plus
/// non-Copy structs (M9) — a struct with at least one needs-drop field
/// moves as a whole, fields and all. Future heap types (`List[T]`,
/// `Dict[K, V]`) will join this set via `needs_drop` too.
pub(crate) fn is_move_type(ty: TypeId, pool: &InternPool) -> bool {
    pool.needs_drop(ty)
}

/// Predicate the ownership walk uses to decide whether a `ValueId`
/// needs a lattice slot. Currently identical to `is_move_type`, but
/// kept as its own name so the walk reads correctly when borrows
/// land and the answer becomes "move OR borrowed-of-move".
pub(crate) fn needs_tracking(ty: TypeId, pool: &InternPool) -> bool {
    is_move_type(ty, pool)
}

// ---------- Lattice ----------

/// How an owner hazard arose — the validator's transfer-event production
/// discriminates moves (ownership leaves this function: a return, a
/// move argument, a match consume) from non-moves (an `inout` pass —
/// the value comes back; a reassign mutation — discharged by the
/// displacement release, not a transfer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HazardKind {
    /// Ownership moved out (move arg, match/return consume, an
    /// aggregate field seat, an arm-expression by-value read).
    Move,
    /// An `inout` pass: the callee may mutate, the value returns.
    InoutPass,
    /// A reassign mutation: the old value is displaced at the store.
    Mutate,
}

/// Per-`ValueId` ownership state. Anything Copy-typed lives in
/// `NotTracked` for its whole lifetime (the walk skips it). Move-
/// typed values start at `Valid` on definition, transition to
/// `Borrowed` while a borrow is live, and to `Moved` once consumed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OwnerState {
    NotTracked,
    Valid,
    Borrowed,
    Moved { moved_at: Span },
}

/// Ownership identity (G2): the Flow [`PlaceId`] that owns the
/// storage — a `Param`/`Local`/`Token`/`Temp`/`MatchResult` place.
/// Names are diagnostic labels only; the analysis path never keys
/// state by name (a `Var` read resolves through the step's
/// `StepFacts.read` place, a write through `StepFacts.write.place`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Owner(pub(crate) PlaceId);

impl Owner {
    /// The `ValueId` codegen resolves this owner by — the place's
    /// identity instruction: a param's virtual ref, a `Local`'s
    /// declaring `VarDecl`, a `Token`'s inst, a `Temp`'s producer, a
    /// match result's match inst. Every Free target / codegen lookup
    /// goes through here (DropOp.target, free_on_reassign values).
    pub(crate) fn value(self, flow: &Flow) -> ValueId {
        match flow.place(self.0) {
            ryo_core::flow::Place::Param { index, .. } => ValueId::param(*index as usize),
            ryo_core::flow::Place::Local { decl, .. }
            | ryo_core::flow::Place::Token { inst: decl, .. }
            | ryo_core::flow::Place::Temp { producer: decl, .. }
            | ryo_core::flow::Place::MatchResult {
                match_inst: decl, ..
            }
            | ryo_core::flow::Place::LoopVar {
                loop_inst: decl, ..
            }
            | ryo_core::flow::Place::View { producer: decl, .. } => *decl,
        }
    }

    /// The owner as an instruction `ValueId`, or `None` for a param
    /// (param identity is its virtual ref, not an instruction). View
    /// owners resolve through their producing slice/conversion inst —
    /// the dense view tables are inst-indexed.
    pub(crate) fn inst_value(self, flow: &Flow) -> Option<ValueId> {
        match flow.place(self.0) {
            ryo_core::flow::Place::Param { .. } => None,
            _ => Some(self.value(flow)),
        }
    }

    /// The diagnostic span of the owning place's identity instruction
    /// (payload lookup — the place names the inst whose span labels
    /// the owner).
    pub(crate) fn span(self, flow: &Flow, regions: &FlowRegions) -> Span {
        match flow.place(self.0) {
            ryo_core::flow::Place::Param { index, .. } => regions.params()[*index as usize].span,
            _ => regions.span(self.value(flow)),
        }
    }
}

/// The step instruction a scheduled drop is anchored on. The ownership
/// pass only ever emits step-anchored (`AfterStep`) positions today —
/// conditionality is expressed by the anchor's block membership, so no
/// other `DropPosition` variant reaches the anchor-order scans. The
/// `expect` pins that invariant at every read site.
pub(crate) fn drop_anchor(fp: &DropOp) -> ValueId {
    fp.position.anchor_inst().expect("step-anchored drop")
}

/// The step/terminator-anchored subset of the schedule. The anchor-order
/// scans reason about instruction order; `BlockStart` drops (the unified cleanup schedule — the
/// unified schedule) fire at block starts and are covered by
/// block-membership passes instead, so they are not anchor-scannable.
pub(crate) fn anchored_drops(sidecar: &FunctionSidecar) -> impl Iterator<Item = &DropOp> {
    sidecar
        .drops
        .iter()
        .filter(|fp| fp.position.anchor_inst().is_some())
}

pub(crate) fn indexed_anchored_drops(
    sidecar: &FunctionSidecar,
) -> impl Iterator<Item = (usize, &DropOp)> {
    sidecar
        .drops
        .iter()
        .enumerate()
        .filter(|(_, fp)| fp.position.anchor_inst().is_some())
}

/// Per-function ownership state. `states` is the lattice itself,
/// keyed by the owning Flow place. `current_owner` maps a binding
/// home place (the `Local`/`Param` place a read or write fact names)
/// to whichever owner currently holds its underlying allocation — a
/// `Var` read step resolves its owner as
/// `current_owner[facts.read].unwrap_or(facts.read)`, so
/// reassignment reseats ownership without disturbing the producing
/// value's state.
pub(crate) type DeadStoreEntry = (StringId, Span, ValueId, PlaceId);
pub(crate) type GenerationSet = BTreeSet<ValueId>;

#[derive(Default, Clone)]
pub(crate) struct Ownership {
    pub states: HashMap<Owner, OwnerState>,
    /// Binding home place → the owner currently seated in it.
    pub current_owner: HashMap<PlaceId, Owner>,
    /// Write generations that can be seated in each binding home on incoming paths.
    /// Unlike `current_owner`, successive parameter-backed writes remain distinct.
    pub current_generations: HashMap<PlaceId, GenerationSet>,
    /// Generations requiring displacement releases at each replacement write.
    pub generation_before_write: HashMap<ValueId, GenerationSet>,
    /// Dense per-instruction owner-place resolution (G2): the place
    /// whose owner an instruction's value IS — the write place for
    /// declarations/assignments, the read place for `Var` reads, the
    /// view place for slices, the temp/token/match-result place for
    /// producers. Built once per body in `analyze_function` from Flow
    /// facts (`temp_of`/`local_of_decl`/`match_result`/`token_places`
    /// plus per-step `StepFacts`); every query of "who owns the value
    /// of inst r" goes through this table instead of re-deriving
    /// storage relationships from TIR shape. `None` for untracked
    /// instructions (slot 0, Copy regions, control payloads).
    pub inst_place: Vec<Option<PlaceId>>,
    /// Param index → the param's place (params are the outermost
    /// scope; their places are built first). A param's entry owner is
    /// `Owner(param_places[idx])`; later reads resolve through `current_owner`.
    pub param_places: Vec<PlaceId>,
    /// Lazily-built document-rank table (the Flow builder's emission
    /// stamp — see `document_rank`), cached so
    /// `record_return_epilogue` does not rebuild the per-function Vec
    /// on every Return (loop convergence re-walks returns several
    /// times). Slot 0 stays 0, so `is_empty` is a safe "not built yet"
    /// sentinel.
    pub order: Vec<u32>,
    /// SSA regions that allocated heap-owned strings during the
    /// forward walk: `StrConst`, `StrConcat`, and Move-typed `Call`
    /// results. Used by the anonymous-temporary-free pass to identify
    /// candidates for scheduling. A temp_owner that ends up bound to
    /// a `VarDecl`/`Assign` is a "named init" and is skipped by the
    /// anon-temp pass (classified statically via `collect_named_inits`)
    /// — it is freed via the last-use / dead-store /
    /// `free_on_reassign` / loop-exit pass instead.
    pub temp_owners: HashSet<Owner>,

    /// Per-`Var`-read snapshot of the owner that was live at the
    /// program point of the read. Populated during the forward walk
    /// (the `Var` step handler) and consulted by the post-walk
    /// last-use passes instead of resolving through `current_owner`'s
    /// end-of-function state — which would misroute reads that precede
    /// a `mut` reassignment to the post-rebind owner. For Move-typed
    /// reads this anchors the last-use Free to the correct allocation.
    /// Dense per-instruction table, sized to the arena.
    pub owner_at_read: Vec<Option<Owner>>,
    /// Generations captured by a read that remains in use after a replacement.
    pub generation_at_read: Vec<Option<GenerationSet>>,
    /// Saved reads whose captured generation was actually consumed by a move.
    pub moved_saved_reads: HashSet<ValueId>,
    /// Homes with at least one saved read spanning a replacement.
    pub replaced_read_homes: HashSet<PlaceId>,
    /// Move state for a saved generation whose home has since been reseated.
    pub displaced_generation_states: HashMap<ValueId, OwnerState>,

    /// Owner selected by `rebind_to_init` at each declaration/assignment write.
    /// Monotone across branch walks, so later reseats cannot rewrite write history.
    pub owner_at_write: HashMap<ValueId, Owner>,

    /// Dense per-parameter `inout` flags derived from `regions.params()[idx].mode`.
    /// The value bound to such a param ESCAPES through write-back, so it
    /// must not be freed by the callee (no last-use/dead-store Free, no
    /// W0001) and must not be moved out — but reassigning the param drops
    /// the old pointee. Constant per function, so branch merges need no
    /// per-field rule for it.
    pub inout_str_params: Vec<bool>,

    /// Conditional reseats observed while walking if/elif/else arms:
    /// bindings that SOME arm reseated while other arms kept
    /// the pre-branch owner. Monotone-accumulating (like
    /// `owner_at_read`) — loop convergence re-walks are deduped at push
    /// time. Consumed by the dead-store drain, which converts the
    /// matching entries into arm-exit drops, and by final cleanup
    /// scheduling for original-generation releases still missing on
    /// untouched paths.
    pub reseat_drops: Vec<ReseatDrop>,

    /// Owners still `Valid` at each `Return`/`ReturnVoid`, snapshotted
    /// mid-walk while the lattice state is path-correct for that exit
    /// point. The function must destroy those regions on that path —
    /// they are dead at the return, but the last-use / temp / drain
    /// passes (which run at function exit) anchor their Frees on OTHER
    /// paths or program points the early return never reaches.
    /// Monotone-accumulating; loop convergence re-walks may record the
    /// same return twice — deduped at scheduling time. Only owners
    /// whose producer is ranked at or before the return in program
    /// order are recorded (`record_return_epilogue`): loop fixed-point
    /// seeding can leave a body-local owner `Valid` at a return it
    /// lexically precedes, and such a value cannot exist on the
    /// return's path.
    pub return_epilogue: Vec<(ValueId, Vec<Owner>)>,

    /// P3 (final spec §3.2): each bound view → the root owner it
    /// projects (re-slices resolve transitively to the original
    /// owner). Monotone (insert-only): a view's root never changes,
    /// and branch-scope-dropped views keep their entry so the P5
    /// deferral on the root survives the merge. Merges first-wins. Sparse keys, like `states`.
    pub root_owner: HashMap<Owner, Owner>,

    /// P2 freeze ranges (final spec §3.2): root owner → its currently
    /// live view bindings. A view is registered when bound (a
    /// `strview`-typed `VarDecl`/`Assign`) and removed when its
    /// projection ends (P4: at its last read, at a rebind that kills
    /// it, at a loop exit for loop-deferred reads, or at a branch
    /// join for branch-local deaths). Consume/mutate sites of the
    /// owner consult this set. `Vec` regions are in registration
    /// (walk) order, which keeps the freeze note's span choice
    /// deterministic.
    pub live_projections: HashMap<Owner, Vec<Owner>>,

    /// Field path (indices from the struct root, see `field_path_of`)
    /// of the str/bytes field a view slices, keyed by view owner.
    /// Present only for field-base projections; whole-struct
    /// operations (drop/move/reassign) check `live_projections` by
    /// root alone, while a `FieldAssign` target check matches the
    /// assigned field's path against these. Monotone like
    /// `root_owner`: a view owner's path never changes, so branch
    /// arms accumulate in place and merges need no rule for it.
    /// Entries for dead views are left behind harmlessly — lookups
    /// only happen for views present in `live_projections`.
    pub projection_fields: HashMap<Owner, Vec<u32>>,

    /// Walk-constant pre-pass liveness (P4): bound view instruction →
    /// its last reading instruction. Views with no entry are never
    /// read — their projection lives to scope end. Constant per
    /// function (computed before the walk), so branch merges need no
    /// per-field rule for it. The branch analysis temporarily refines
    /// entries per arm (see `arm_last_reads`) and restores them at
    /// each arm's end. Dense per-instruction table, sized like
    /// `origin`.
    pub view_last_use: Vec<Option<ValueId>>,

    /// Walk-constant pre-pass liveness (P4 per-arm refinement): the
    /// arm's Flow IR entry block → per-arm (view instruction → its
    /// last read within that arm's blocks), recorded by the liveness
    /// pre-pass for every if/match arm. Consulted via
    /// `refine_view_liveness_for_arm`; [`Analysis`] tri-state: a
    /// missing/`Unavailable` entry never refines (conservative
    /// over-liveness), a `Present` map overrides/kills per view.
    /// Constant per function, so branch merges need no per-field rule.
    pub arm_last_reads: HashMap<BlockId, Analysis<HashMap<ValueId, ValueId>>>,

    /// Walk-constant pre-pass liveness (P4): view instruction → the
    /// loop at whose exit the projection dies. A view whose last read
    /// sits inside a loop its creation is outside of re-executes on
    /// later iterations, so it stays live through the whole loop.
    /// Dense per-instruction table, sized to the arena.
    pub view_defer_loop: Vec<Option<ValueId>>,

    /// Walk-constant pre-pass structure: per-instruction loop nesting
    /// as parent-pointer chains (`inst` → innermost enclosing
    /// `WhileLoop`/`ForRange`, plus the enclosing-loop count).
    /// Computed in one traversal before the walk so the liveness
    /// passes and the redundant-materialize pass look nesting up
    /// instead of re-walking the body per query. Constant per
    /// function, so branch merges need no per-field rule for it.
    /// Dense per-instruction tables, sized like `origin`; `None` /
    /// depth 0 means "not nested".
    pub loop_nesting: LoopNesting,

    /// Views whose projection ends at the current statement's end
    /// (P4). Drained at statement-root steps, so a read and a consume
    /// within the same statement both see the view as live
    /// (borrow-for-the-whole-statement semantics, matching Rule 7).
    pub pending_dying: Vec<Owner>,

    /// W0003 case-B support (M8.4.1.2): every move, mutation
    /// (reassign), or `inout` pass of a tracked owner the walk
    /// observed, as `(owner, site, kind)` triples. Monotone-accumulating
    /// like `reseat_drops` — loop convergence re-walks may push duplicates
    /// (queries are `any()`-shaped, so no dedup is needed). Read by
    /// the post-walk redundant-materialize pass to classify escapes of
    /// the copy and defensive-copy hazards on the view's root owner, by
    /// the return-epilogue pass (consumed bindings), and by the cleanup
    /// validator, which turns `Move` hazards at Return sites into
    /// return-TRANSFER events and `Move` hazards at call/match sites
    /// into call-transfer events (the validator's per-path coverage
    /// discharges obligations only through transfers and releases —
    /// `InoutPass`/`Mutate` hazards are neither: the value returns from
    /// the pass, and a reassign's discharge is its displacement release).
    pub owner_hazards: Vec<(Owner, ValueId, HazardKind)>,

    /// View-creating insts over borrowed-param bases, recorded by the
    /// walk (`record_promo_candidate`, anchored to its enclosing
    /// statement via the walk's `stmt_of` table). Consumed by the
    /// post-walk promotion-free scheduling pass in `analyze_function`.
    pub(crate) promo_candidates: Vec<PromoCandidate>,
}

impl Ownership {
    /// Read a dense per-instruction slot. Refs outside the arena read
    /// as no entry; param sentinels never key these tables (the
    /// `debug_assert!` pins that invariant).
    pub(crate) fn dense_get<V: Copy>(table: &[Option<V>], r: ValueId) -> Option<V> {
        debug_assert!(!r.is_param());
        table.get(r.index()).copied().flatten()
    }

    /// Write a dense per-instruction slot (overwriting, matching the
    /// old `HashMap::insert` semantics).
    pub(crate) fn dense_set<V>(table: &mut [Option<V>], r: ValueId, v: V) {
        debug_assert!(!r.is_param());
        table[r.index()] = Some(v);
    }

    pub(crate) fn generations_at_read(&self, read: ValueId) -> Option<&GenerationSet> {
        debug_assert!(!read.is_param());
        self.generation_at_read.get(read.index())?.as_ref()
    }

    /// Allocations captured by a saved read when its current home owner
    /// would instead name later replacements.
    pub(crate) fn saved_generations_at_operand(
        &self,
        flow: &Flow,
        operand: ValueId,
        owner: Owner,
    ) -> Option<GenerationSet> {
        if operand.is_param() {
            return None;
        }
        let home = flow.step_of(operand).and_then(|step| step.facts.read)?;
        if owner != Owner(home) {
            return None;
        }
        let generations = self
            .generations_at_read(operand)?
            .iter()
            .copied()
            .filter(|&generation| {
                if generation.is_param() {
                    return generation != owner.value(flow);
                }
                let source = match flow.values().inst(generation).tag {
                    ryo_core::tir::TirTag::VarDecl => {
                        flow.values().var_decl_view(generation).initializer
                    }
                    ryo_core::tir::TirTag::Assign => flow.values().assign_view(generation).value,
                    _ => return generation != owner.value(flow),
                };
                parameter_owner_place(flow, source).is_some() || generation != owner.value(flow)
            })
            .collect::<GenerationSet>();
        (!generations.is_empty()).then_some(generations)
    }

    /// Whether a saved generation moved on the merged paths reaching the join.
    pub(crate) fn saved_read_moved_on_merged_paths(&self, flow: &Flow, read: ValueId) -> bool {
        let Some(home) = flow.step_of(read).and_then(|step| step.facts.read) else {
            return self.moved_saved_reads.contains(&read);
        };
        if Self::dense_get(&self.owner_at_read, read) == Some(Owner(home)) {
            return self
                .saved_generations_at_operand(flow, read, Owner(home))
                .is_some_and(|generations| {
                    generations.iter().any(|generation| {
                        matches!(
                            self.displaced_generation_states.get(generation),
                            Some(OwnerState::Moved { .. })
                        )
                    })
                });
        }
        self.moved_saved_reads.contains(&read)
    }

    /// Move state for an operand, including displaced saved generations.
    pub(crate) fn owner_state_at_operand(
        &self,
        flow: &Flow,
        operand: ValueId,
        owner: Owner,
    ) -> Option<OwnerState> {
        if let Some(generations) = self.saved_generations_at_operand(flow, operand, owner) {
            let mut merged = OwnerState::NotTracked;
            for generation in generations {
                let state = self
                    .displaced_generation_states
                    .get(&generation)
                    .cloned()
                    .unwrap_or(OwnerState::Valid);
                match state {
                    OwnerState::Moved { .. } => return Some(state),
                    OwnerState::Valid if merged == OwnerState::NotTracked => {
                        merged = OwnerState::Valid;
                    }
                    OwnerState::Borrowed => merged = OwnerState::Borrowed,
                    OwnerState::Valid | OwnerState::NotTracked => {}
                }
            }
            return Some(merged);
        }
        self.states.get(&owner).cloned()
    }

    /// The owner whose storage an instruction's value IS (G2): the
    /// place recorded in `inst_place`, resolved through the binding
    /// home map when the place is a binding someone may have reseated
    /// (a `Var` read of `x` resolves to the owner currently seated in
    /// `x`'s home; a fresh temp/token/result resolves to itself). An
    /// inst with no place (error-shaped TIR, unregistered reads) maps
    /// to the shared `UNTRACKED` owner — `NotTracked` in the lattice,
    /// exactly the old `Owner::Inst` fallback's behavior.
    pub(crate) fn underlying_owner(&self, r: ValueId) -> Owner {
        if !r.is_param()
            && let Some(owner) = Self::dense_get(&self.owner_at_read, r)
        {
            return owner;
        }
        if let Some(index) = r.as_param_index() {
            let place = self.param_places[index as usize];
            return self
                .current_owner
                .get(&place)
                .copied()
                .unwrap_or(Owner(place));
        }
        match self.inst_place[r.index()] {
            Some(p) => self.current_owner.get(&p).copied().unwrap_or(Owner(p)),
            None => Owner(UNTRACKED_PLACE),
        }
    }

    /// The owner identity for a value-producing instruction that is
    /// its own storage (fresh temps, tokens, match results): the
    /// inst's own place, panicking if the inst is not an owner.
    pub(crate) fn owner_of_inst(&self, r: ValueId) -> Owner {
        Owner(self.inst_place[r.index()].expect("inst has an owner place"))
    }
}

/// The shared owner for instructions with no resolvable place
/// (error-shaped TIR) — never seated, so `states` reads `NotTracked`
/// and every transition no-ops, mirroring the old `Owner::Inst`
/// fallback for unregistered regions.
pub(crate) const UNTRACKED_PLACE: PlaceId = PlaceId(u32::MAX);

/// The owner place an instruction's value IS (G2), derived from Flow
/// facts alone: the write place for declarations/assignments, the read
/// place for `Var`/`FieldAccess` reads (the chain's root — Flow
/// resolves it at build), the view place for slices/conversions, the
/// temp place for producers. `None` for untracked instructions.
pub(crate) fn flow_owner_place(flow: &Flow, r: impl Into<ValueId>) -> Option<PlaceId> {
    let r = r.into();
    if let Some(p) = flow.temp_of(r) {
        return Some(p);
    }
    let step = flow.step_of(r)?;
    let f = step.facts;
    // View before read: a `ToView` step's read names its BASE, but the
    // step's value IS the new view.
    f.write.map(|w| w.place).or(f.view).or(f.read)
}

pub(crate) fn saved_read_replaced(flow: &Flow, value: ValueId) -> bool {
    let Some(home) = flow.step_of(value).and_then(|step| step.facts.read) else {
        return false;
    };
    let read_order = flow.order_of(value).unwrap_or(0);
    flow.steps.iter().any(|step| {
        step.facts.write.is_some_and(|write| {
            write.place == home
                && write.kind == ryo_core::flow::WriteKind::Replace
                && flow.order_of(step.inst).unwrap_or(0) > read_order
        })
    })
}

#[cfg(debug_assertions)]
pub(crate) fn parameter_backed_saved_read_home(flow: &Flow, value: ValueId) -> Option<PlaceId> {
    let home = flow.step_of(value).and_then(|step| step.facts.read)?;
    let read_order = flow.order_of(value).unwrap_or(0);
    let first_replacement = flow
        .steps
        .iter()
        .filter(|step| {
            step.facts.write.is_some_and(|write| {
                write.place == home
                    && write.kind == ryo_core::flow::WriteKind::Replace
                    && flow.order_of(step.inst).unwrap_or(0) > read_order
            })
        })
        .filter_map(|step| flow.order_of(step.inst))
        .min()?;
    let used_after_replacement = flow
        .uses_of(value)
        .iter()
        .any(|usage| flow.order_of(usage.user).unwrap_or(0) > first_replacement);
    if !used_after_replacement {
        return None;
    }
    flow.steps
        .iter()
        .any(|step| {
            let Some(write) = step.facts.write else {
                return false;
            };
            if write.place != home {
                return false;
            }
            let source = match (flow.values().inst(step.inst).tag, write.kind) {
                (ryo_core::tir::TirTag::VarDecl, ryo_core::flow::WriteKind::Init) => {
                    flow.values().var_decl_view(step.inst).initializer
                }
                (ryo_core::tir::TirTag::Assign, ryo_core::flow::WriteKind::Replace) => {
                    flow.values().assign_view(step.inst).value
                }
                _ => return false,
            };
            parameter_owner_place(flow, source).is_some()
        })
        .then_some(home)
}

/// The original parameter place read by a direct operand or parameter-backed expression.
pub(crate) fn parameter_owner_place(flow: &Flow, r: impl Into<ValueId>) -> Option<PlaceId> {
    let r = r.into();
    if let Some(index) = r.as_param_index() {
        return flow
            .places
            .iter()
            .position(|place| {
                matches!(place, ryo_core::flow::Place::Param { index: param, .. } if *param == index)
            })
            .map(|place| PlaceId(place as u32));
    }
    let place = flow_owner_place(flow, r)?;
    matches!(flow.place(place), ryo_core::flow::Place::Param { .. }).then_some(place)
}

/// One conditional-reseat observation, recorded by
/// `analyze_if_cascade` after walking an if's arms. `reseat_owners` is the
/// set of owners the binding was reseated TO across the arms;
/// `unchanged_exits` are blocks that jump to the join with the original
/// owner still valid. Release it after the arm's last use.
#[derive(Clone, Debug)]
pub(crate) struct ReseatDrop {
    pub if_stmt: ValueId,
    pub home: PlaceId,
    pub pre_owner: Owner,
    pub reseat_owners: HashSet<Owner>,
    pub unchanged_exits: Vec<BlockId>,
}

/// A `Slice`/`ToView` instruction whose base is a borrowed `str`/`bytes`
/// parameter. Codegen promotes the callee's inline copy of the param to
/// heap for such bases; the post-walk pass schedules the free.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PromoCandidate {
    /// The `Slice`/`ToView` instruction.
    pub(crate) view_inst: ValueId,
    /// Its base operand (a `Var` of the borrowed param).
    pub(crate) base: ValueId,
    /// The statement being walked when the inst was visited: the
    /// binding statement for bound views, the enclosing statement for
    /// transient slices.
    pub(crate) stmt: ValueId,
}

#[derive(Clone)]
pub(crate) enum LoopHeightCapOverride {
    #[cfg_attr(not(test), allow(dead_code))]
    Uniform(usize),
    #[cfg(test)]
    Sequence(std::collections::VecDeque<Option<usize>>),
}

#[derive(Debug)]
pub enum OwnershipError {
    IncompatibleArtifacts(String),
    LoopDidNotConverge {
        function: String,
        span: Span,
        passes: usize,
    },
}

impl std::fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompatibleArtifacts(message) => f.write_str(message),
            Self::LoopDidNotConverge {
                function, passes, ..
            } => write!(
                f,
                "ownership analysis for function `{function}` did not converge within {passes} passes"
            ),
        }
    }
}

impl std::error::Error for OwnershipError {}

impl From<String> for OwnershipError {
    fn from(message: String) -> Self {
        Self::IncompatibleArtifacts(message)
    }
}

/// Validate move safety for every function body. Emits diagnostics
/// into `sink`. Returns an [`OwnershipSidecar`] that codegen consults
/// to decide where to emit `ryo_str_free` calls. The TIR itself is
/// never mutated. Each sidecar entry is keyed by its TIR declaration ID.
/// `flows` is the canonical Flow IR per body, built once per pipeline run
/// right after sema and shared with codegen.
///
/// Warnings (W0001/W0003/W0004) are buffered and flushed only if the
/// whole unit compiles without errors — an error that fired anywhere,
/// in any function and from any stage, makes every derived warning
/// noise ("declared but never used" for a binding whose use failed to
/// compile, etc.). Ordinary source diagnostics still allow analysis to
/// complete with a full sidecar for tooling. Typed analysis failures
/// abort the unit, and [`try_check`] returns no sidecar.
pub fn check(
    tirs: &[Tir],
    flows: &[ryo_core::flow::Flow],
    pool: &InternPool,
    sink: &mut DiagSink,
) -> OwnershipSidecar {
    try_check(tirs, flows, pool, sink).expect("ownership analysis failed")
}

/// Reject incompatible analysis inputs before reading body-local indices.
pub fn try_check(
    tirs: &[Tir],
    flows: &[ryo_core::flow::Flow],
    pool: &InternPool,
    sink: &mut DiagSink,
) -> Result<OwnershipSidecar, OwnershipError> {
    try_check_with_optimizations(tirs, flows, pool, sink, true, None)
}

/// Analyze required cleanup with optional allocation reuse disabled.
pub fn check_without_optimizations(
    tirs: &[Tir],
    flows: &[Flow],
    pool: &InternPool,
    sink: &mut DiagSink,
) -> Result<OwnershipSidecar, OwnershipError> {
    try_check_with_optimizations(tirs, flows, pool, sink, false, None)
}

#[cfg(test)]
pub(crate) fn try_check_with_loop_budget_override(
    tirs: &[Tir],
    flows: &[Flow],
    pool: &InternPool,
    sink: &mut DiagSink,
    override_: LoopHeightCapOverride,
) -> Result<OwnershipSidecar, OwnershipError> {
    try_check_with_optimizations(tirs, flows, pool, sink, true, Some(override_))
}

fn try_check_with_optimizations(
    tirs: &[Tir],
    flows: &[Flow],
    pool: &InternPool,
    sink: &mut DiagSink,
    optional_optimizations: bool,
    loop_height_cap_override: Option<LoopHeightCapOverride>,
) -> Result<OwnershipSidecar, OwnershipError> {
    if tirs.len() != flows.len() {
        return Err("ownership requires one Flow per typed body"
            .to_owned()
            .into());
    }
    for (tir, flow) in tirs.iter().zip(flows) {
        flow.require_body(tir)?;
    }
    try_check_flows_with_optimizations(
        flows,
        pool,
        sink,
        optional_optimizations,
        loop_height_cap_override,
    )
}

pub fn check_flow(flow: &Flow, pool: &InternPool, sink: &mut DiagSink) -> OwnershipSidecar {
    check_flows(std::slice::from_ref(flow), pool, sink)
}

pub fn check_flows(flows: &[Flow], pool: &InternPool, sink: &mut DiagSink) -> OwnershipSidecar {
    try_check_flows_with_optimizations(flows, pool, sink, true, None)
        .expect("ownership analysis failed")
}

fn try_check_flows_with_optimizations(
    flows: &[Flow],
    pool: &InternPool,
    sink: &mut DiagSink,
    optional_optimizations: bool,
    loop_height_cap_override: Option<LoopHeightCapOverride>,
) -> Result<OwnershipSidecar, OwnershipError> {
    for flow in flows {
        // Includes the layout and current-content checks of `require_analysis`.
        flow.require_available(pool)?;
    }
    #[cfg(all(test, debug_assertions))]
    cleanup_validation::clear_test_ownerships();
    let mut sidecar = OwnershipSidecar::default();
    let synth = materialization::SynthCalleeIds::resolve(pool);
    let mut warnings = DiagSink::new();
    for flow in flows {
        let regions = FlowRegions::new(flow);
        let mut func_sidecar = FunctionSidecar::for_analysis(flow, pool)?;
        analyze_function(
            &regions,
            flow,
            pool,
            &synth,
            sink,
            &mut warnings,
            &mut func_sidecar,
            optional_optimizations,
            loop_height_cap_override.clone(),
        )?;
        sidecar.insert(regions.decl(), func_sidecar)?;
    }
    if !sink.has_errors() {
        for d in warnings.into_diags() {
            sink.emit(d);
        }
    }
    Ok(sidecar)
}

#[allow(clippy::too_many_lines)]
fn initialize_function_ownership(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
) -> Ownership {
    let mut own = Ownership {
        inout_str_params: vec![false; regions.params().len()],
        // Dense per-instruction tables, sized to the arena (slot 0 is
        // the reserved sentinel and stays empty). `loop_nesting` /
        // `view_last_use` / `view_defer_loop` are initialized by the
        // pre-pass assignments below instead.
        owner_at_read: vec![None; regions.len()],
        generation_at_read: vec![None; regions.len()],
        ..Ownership::default()
    };

    // M8.4: view-liveness pre-pass (P4, final spec §3.2). The walk
    // consults these walk-constant tables to know when it passes a
    // projection's last use (and which loop exit defers it). The
    // nesting map the deferral table is derived from is computed first;
    // both are built from Flow IR blocks (see views.rs / loops.rs).
    own.loop_nesting = collect_loop_nesting(regions, flow);
    let liveness = collect_view_liveness(regions, flow, pool, &own.loop_nesting);
    own.view_last_use = liveness.last_use;
    own.view_defer_loop = liveness.defer_to_loop;
    own.arm_last_reads = liveness.arm_last_reads;

    // G2: dense owner-place resolution, built once per body from Flow
    // facts — the single source of "which place owns inst r's value".
    // Param places are minted first (the outermost scope), then
    // temp/token/match-result producers, then per-step facts (write
    // beats read beats view).
    own.inst_place = vec![None; regions.len()];
    own.param_places = vec![PlaceId(u32::MAX); regions.params().len()];
    for (i, place) in flow.places.iter().enumerate() {
        if let ryo_core::flow::Place::Param { index, .. } = place {
            own.param_places[*index as usize] = PlaceId(i as u32);
        }
    }
    debug_assert!(
        own.param_places.iter().all(|p| p.0 != u32::MAX),
        "every param has a place"
    );
    for (inst, place) in own
        .inst_place
        .iter_mut()
        .enumerate()
        .take(regions.len())
        .skip(1)
    {
        let r = ValueId::from_raw(u32::try_from(inst).expect("TIR arena index fits u32"));
        if let Some(p) = flow.temp_of(r) {
            *place = Some(p);
        } else if let Some(p) = flow.match_result(r) {
            *place = Some(p);
        } else if let Some(p) = flow_owner_place(flow, r) {
            *place = Some(p);
        }
    }
    for (owner_inst, places) in flow.token_places_iter() {
        // The token refs come from the producing instruction's wire —
        // a match's by-move refs, a destructure's bound-owner refs.
        let refs = match regions.inst(owner_inst).tag {
            TirTag::Match => regions.match_by_move_owner_refs(owner_inst, pool),
            TirTag::Destructure => regions.destructure_bound_owner_refs(owner_inst),
            other => unreachable!("token places only for matches/destructures: {other:?}"),
        };
        debug_assert_eq!(refs.len(), places.len(), "token/place mismatch");
        for (r, p) in refs.iter().zip(places) {
            own.inst_place[r.index()] = Some(*p);
        }
    }

    // Initialise per-parameter state. Move-typed params start at
    // `Valid` (the callee owns them); borrowed and inout params start
    // at `Borrowed` (the callee does not own the buffer — inout adds
    // mutability, not ownership). Copy-typed params skip the lattice
    // entirely. Non-inout parameters participate in dead-store analysis;
    // inout write-back is caller-visible even without an explicit read.
    for (idx, param) in regions.params().iter().enumerate() {
        let home = own.param_places[idx];
        let owner = Owner(home);
        if needs_tracking(param.ty, pool) {
            let state = match param.mode {
                ParamMode::Move => OwnerState::Valid,
                ParamMode::Borrow | ParamMode::Inout => OwnerState::Borrowed,
            };
            own.states.insert(owner, state);
            if param.mode == ParamMode::Inout {
                own.inout_str_params[idx] = true;
            }
        }
        own.current_owner.insert(own.param_places[idx], owner);
    }

    own
}

#[allow(clippy::too_many_arguments)]
fn analyze_function(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    synth: &materialization::SynthCalleeIds,
    sink: &mut DiagSink,
    warnings: &mut DiagSink,
    sidecar: &mut FunctionSidecar,
    optional_optimizations: bool,
    loop_height_cap_override: Option<LoopHeightCapOverride>,
) -> Result<(), OwnershipError> {
    let mut own = initialize_function_ownership(regions, flow, pool);
    let dead_stores =
        DeadStoreAnalysis::analyze_with_nesting(regions, flow, pool, &own.loop_nesting);

    // The forward walk, driven by Flow IR: the driver iterates blocks
    // in construction order; each block's steps run in evaluation
    // order, then the terminator dispatches (if-cascade / match /
    // loop / return epilogue). Construct handlers walk their sub-
    // regions and mark them processed, so the id-ordered driver never
    // re-processes them; join/exit blocks stay unmarked and are
    // processed later with the merged state. Dead continuations the
    // regions never reach (statements after a return/break) are
    // processed inline by the driver in block order.
    let mut w = Walk::new(regions, flow, pool, &dead_stores, loop_height_cap_override);
    let epoch = w.next_epoch();
    for b in flow.forward_order() {
        if w.is_processed(b) {
            continue;
        }
        w.walk_region(
            &mut own,
            sink,
            sidecar,
            b,
            RegionStop::At(BlockId::NONE),
            epoch,
        )?;
    }
    // Owner-keyed last-use reads and per-name latest reads were
    // recorded at `Var` steps during the walk (see `Walk::last_use`) —
    // the Flow IR replacement for the old post-walk `collect_last_uses`
    // scan, with identical recording rules (by-name latest read; the
    // per-read `owner_at_read` snapshot keys the owner map).
    let last_use = std::mem::take(&mut w.last_use);
    let last_read_by_name = std::mem::take(&mut w.last_read_by_name);
    // P5 (final spec §3.2): root owner → every view that ever
    // projected it (sorted for deterministic iteration).
    // Program-order ranks, built once per function and shared by the
    // P5 deferral (`defer_anchor`) and the redundant-materialize pass.
    // G2: the document rank table is the Flow builder's emission
    // stamp, dense per instruction (0 = unstamped). Same shape as the
    // old `program_order` table — every consumer's comparisons carry
    // over.
    let order: Vec<u32> = (0..regions.len() as u32)
        .map(|i| {
            if i == 0 {
                0
            } else {
                flow.order_of(ValueId::from_raw(i)).unwrap_or(0)
            }
        })
        .collect();
    // Values assigned inside a loop to a binding declared BEFORE it
    // survive the loop — driven by the walk-recorded body regions and
    // document-order ranks (see loops.rs).
    let loop_carried_owners: HashSet<ValueId> = collect_loop_carried_owners(regions, flow, &w);
    let mut projections_of: HashMap<Owner, Vec<ValueId>> = HashMap::new();
    for (view, root) in &own.root_owner {
        if let Some(vi) = view.inst_value(flow) {
            projections_of.entry(*root).or_default().push(vi);
        }
    }
    for views in projections_of.values_mut() {
        views.sort_by_key(|v| v.raw());
    }
    // Owners already covered by a displacement release must not be
    // scheduled again via the last-use pass — that would double-free
    // the same allocation. (Pre-rebind owners are now reachable from
    // last_use after the `owner_at_read` snapshot fix; without this
    // guard a pre-rebind owner would receive both a reassign-Free and
    // a last-use-Free.)
    //
    // EXCEPTION: a reassign target that is STILL its binding's current
    // owner at function exit needs the last-use Free after all. That
    // happens when the reseat was branch-divergent: the merge keeps the
    // pre-branch owner (a reseat inside one arm does not survive the
    // join), so on the not-taken path the binding still owns the
    // pre-reassign allocation. Codegen emits the Free from the binding's
    // current `FatLocals`, which is the path-correct buffer.
    // Unreachable reseats cannot cover a live value's cleanup.
    let reassign_targets: HashSet<Owner> = own
        .owner_hazards
        .iter()
        .filter(|(_, site, kind)| {
            *kind == HazardKind::Mutate
                && flow
                    .step_block_of(*site)
                    .is_some_and(|block| !flow.blocks[block.0 as usize].unreachable)
        })
        .map(|(owner, _, _)| *owner)
        .collect();
    // Identity and displacement-only reassign points per binding, plus
    // owner-value → binding maps (see the helpers for their consumers).
    let (_reassign_orders, displacement_orders, decl_of_init, assign_value_of) =
        binding_value_maps(regions, sidecar, &order);
    let live_binding_owners: HashSet<Owner> = own.current_owner.values().copied().collect();
    // Owners that escape through an `inout str` param's write-back
    // pointer at function exit: whatever value is CURRENTLY bound to each
    // inout parameter index leaves the function alive, so neither the
    // last-use pass nor the dead-store drain may free it (or warn about it).
    let inout_escape_owners: HashSet<Owner> = own
        .inout_str_params
        .iter()
        .enumerate()
        .filter(|(_, inout)| **inout)
        .filter_map(|(idx, _)| own.current_owner.get(&own.param_places[idx]).copied())
        .collect();
    let cleanup = CleanupContext {
        regions,
        flow,
        pool,
        fire_points: ryo_core::flow::fire_points::FirePoints::new(flow),
        dominators: std::cell::OnceCell::new(),
        order: &order,
        projections_of: &projections_of,
        last_use: &last_use,
        last_read_by_name: &last_read_by_name,
        loop_carried_owners: &loop_carried_owners,
        reassign_targets: &reassign_targets,
        live_binding_owners: &live_binding_owners,
        inout_escape_owners: &inout_escape_owners,
        reassign_orders: &_reassign_orders,
        displacement_orders: &displacement_orders,
        decl_of_init: &decl_of_init,
        assign_value_of: &assign_value_of,
        dead_stores: &dead_stores,
    };
    schedule_last_use_frees(&cleanup, &own, sidecar);

    schedule_anonymous_temp_frees(&cleanup, &own, sidecar);

    schedule_promotion_frees(&cleanup, &mut own, sidecar, &w.block_order);

    drain_dead_stores(&cleanup, &own, sidecar, warnings);

    // W0003 case B (M8.4.1.2): redundant bound materializations. Runs
    // after the walk so the escape classification it reuses — final
    // lattice states plus the hazard log — is complete.
    warn_redundant_materialize(
        regions,
        flow,
        pool,
        synth,
        &own,
        &dead_stores,
        &order,
        warnings,
    );

    // W0004: bound `to_bytes()` copies that never mutate nor escape.
    // Same post-walk shape as W0003 case B, plus the last-use map to
    // bound the window where a receiver hazard collides with the
    // suggested view.
    warn_redundant_to_bytes(
        regions,
        flow,
        pool,
        synth,
        &own,
        &dead_stores,
        &order,
        &last_use,
        warnings,
    );

    finalize_cleanup(&cleanup, &own, sidecar, optional_optimizations, sink)?;
    Ok(())
}

#[cfg(test)]
mod tests;
