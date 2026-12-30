//! `if` / `elif` / `else` cascade analysis and the operand/step
//! helpers the arm walks share: the CFG-join cascade driver
//! (`analyze_if_cascade` — snapshot, per-arm walks, any-Moved-wins
//! merge, arm-conditional Frees, join-time projection prune), the
//! arm-reseat collector, the operand use-safety checks
//! (`check_operands_moved`), and the small binding helpers the VarDecl
//! /Assign steps seat regions through (`rebind_to_init`,
//! `inout_escape_owner`).

use super::super::FlowRegions;
use super::super::{
    BranchState, GenerationSet, Owner, OwnerState, Ownership, RegionStop, ReseatDrop,
    UNTRACKED_PLACE, check_use_moved, collect_region, drain_dying_views, needs_tracking,
    owner_sort_key, parameter_owner_place, prune_branch_dead_projections, saved_read_replaced,
    walk_if_arm,
};
use super::Walk;
use ryo_core::diag::DiagSink;
use ryo_core::flow::ValueId;
use ryo_core::flow::{BlockId, DropOp, DropPosition, Flow, PlaceId, Terminator, WriteKind};
use ryo_core::ownership::FunctionSidecar;
use ryo_core::tir::{TirData, TirTag};
use ryo_core::types::InternPool;
use std::collections::{HashMap, HashSet};
/// The `check_use_moved` half of the old `recurse_operands`: operand
/// steps already ran (block iteration order), so only the parent's
/// use-safety checks remain. Mirrors the old recursion's shapes.
pub(super) fn check_operands_moved(
    regions: &FlowRegions,
    pool: &InternPool,
    own: &Ownership,
    sink: &mut DiagSink,
    r: ValueId,
) {
    let inst = *regions.inst(r);
    match inst.data {
        TirData::UnOp(o) => {
            if needs_tracking(regions.ty(o), pool) {
                check_use_moved(regions, pool, own, sink, o, regions.span(o));
            }
        }
        TirData::BinOp { lhs, rhs } => {
            for op in [lhs, rhs] {
                if needs_tracking(regions.ty(op), pool) {
                    check_use_moved(regions, pool, own, sink, op, regions.span(op));
                }
            }
        }
        TirData::Slice { base, start, end } => {
            // M8.4: slicing is a non-consuming read of the base.
            if needs_tracking(regions.ty(base), pool) {
                check_use_moved(regions, pool, own, sink, base, regions.span(base));
            }
            for bound in [start, end].into_iter().flatten() {
                if needs_tracking(regions.ty(bound), pool) {
                    check_use_moved(regions, pool, own, sink, bound, regions.span(bound));
                }
            }
        }
        TirData::FieldAccess { object, .. } => {
            // M9: a field access reads its object (non-consuming).
            if needs_tracking(regions.ty(object), pool) {
                check_use_moved(regions, pool, own, sink, object, regions.span(object));
            }
        }
        TirData::Extra(_)
        | TirData::None
        | TirData::Int(_)
        | TirData::Float(_)
        | TirData::Str(_)
        | TirData::Bool(_)
        | TirData::Var(_) => {}
    }
}

/// CFG join for `if` / `elif` / `else`, driven by the recorded Flow IR
/// arm blocks. Semantics identical to the old statement-recursive
/// `analyze_if_stmt`: snapshot, walk each arm from the snapshot, merge
/// (any-Moved-wins over arms that reach the join), schedule
/// arm-conditional Frees for owners that diverge across arms, record
/// conditional reseats, prune projections whose last use is inside the
/// cascade. Block membership replaces the old TIR subtree sets; the
/// else-less fallthrough is the (empty) recorded else block, walked
/// uniformly. Returns the cascade's join block (continuation).
#[allow(clippy::too_many_arguments)]
pub(super) fn analyze_if_cascade(
    w: &mut Walk<'_>,
    own: &mut Ownership,
    sink: &mut DiagSink,
    sidecar: &mut FunctionSidecar,
    fb: BlockId,
    if_inst: ValueId,
    epoch: u32,
) -> Result<Option<BlockId>, super::super::OwnershipError> {
    let regions = w.regions;
    let view = regions.if_stmt_view(if_inst);
    let arms = w.flow.branch_arm_blocks(if_inst);
    let join = arms.join;
    // P4 lift (final spec §3.2): a projection whose last use is the
    // condition is dead before any arm runs — drain now so every arm
    // starts from the same freeze state. (The condition's steps ran in
    // `fb` before this dispatch.)
    drain_dying_views(own);

    // Arm body entries: then body, each elif's `then_` successor, the
    // else/fallthrough block (empty for an else-less if).
    let mut arm_entries: Vec<BlockId> = Vec::with_capacity(2 + view.elif_branches.len());
    arm_entries.push(arms.then_block);
    for &holder in &arms.elif_blocks {
        let Terminator::Branch { then_, .. } = *w.flow.term(holder) else {
            unreachable!("recorded elif block holds a Branch")
        };
        arm_entries.push(then_);
    }
    arm_entries.push(arms.else_block);

    // The full cascade block set (cond chains + arm regions) precomputed
    // for the per-arm freeze refinement and the join-time prune — the
    // Flow IR replacement for the old `collect_reachable` subtree sets.
    let mut cascade_blocks: Vec<BlockId> = vec![fb];
    let mut arm_regions: Vec<Vec<BlockId>> = Vec::with_capacity(arm_entries.len());
    for &entry in &arm_entries {
        let (region, _) = collect_region(w.flow, &mut w.region_scratch, entry, |b| {
            RegionStop::At(join).kind(b)
        });
        cascade_blocks.extend_from_slice(&region);
        arm_regions.push(region);
    }
    let mut cond_chains: Vec<(BlockId, BlockId)> = Vec::with_capacity(arms.elif_blocks.len());
    let Terminator::Branch { else_, .. } = *w.flow.term(fb) else {
        unreachable!("cascade entry block holds a Branch")
    };
    let mut prev_else = else_;
    for &holder in &arms.elif_blocks {
        let (chain, _) = collect_region(w.flow, &mut w.region_scratch, prev_else, |b| {
            RegionStop::Through(holder).kind(b)
        });
        cascade_blocks.extend_from_slice(&chain);
        cond_chains.push((prev_else, holder));
        let Terminator::Branch { else_, .. } = *w.flow.term(holder) else {
            unreachable!("recorded elif block holds a Branch")
        };
        prev_else = else_;
    }
    debug_assert_eq!(prev_else, arms.else_block, "cascade else chain");
    let cascade_set: HashSet<BlockId> = cascade_blocks.iter().copied().collect();

    let snap = own.snapshot_branch();
    let mut branch_results: Vec<BranchState> = Vec::with_capacity(arm_entries.len());
    let mut falls_through: Vec<bool> = Vec::with_capacity(arm_entries.len());
    let mut arm_lasts: Vec<Option<ValueId>> = Vec::with_capacity(arm_entries.len());

    // Then arm (index 0).
    let (state, falls, last) = walk_if_arm(
        w,
        own,
        sink,
        sidecar,
        &arm_regions,
        &cascade_set,
        &snap,
        0,
        Some(arms.then_block),
        join,
        epoch,
    )?;
    branch_results.push(state);
    falls_through.push(falls);
    arm_lasts.push(last);

    // Elif arms: the cond chain walks first (with the snapshot state,
    // like the old visit_expr(elif.cond)), then the body.
    for e in 0..view.elif_branches.len() {
        let (chain_entry, holder) = cond_chains[e];
        w.walk_region(
            own,
            sink,
            sidecar,
            chain_entry,
            RegionStop::Through(holder),
            epoch,
        )?;
        drain_dying_views(own);
        let body = arm_entries[1 + e];
        let (state, falls, last) = walk_if_arm(
            w,
            own,
            sink,
            sidecar,
            &arm_regions,
            &cascade_set,
            &snap,
            1 + e,
            Some(body),
            join,
            epoch,
        )?;
        branch_results.push(state);
        falls_through.push(falls);
        arm_lasts.push(last);
    }

    // Else arm — uniform walk; for an else-less if the region is the
    // empty synthetic fallthrough block, which contributes the
    // pre-branch state and reaches the join (the old pseudo-arm).
    let else_key = if view.else_stmts.is_some() {
        Some(arms.else_block)
    } else {
        None
    };
    let last_index = arm_entries.len() - 1;
    let (state, falls, last) = walk_if_arm(
        w,
        own,
        sink,
        sidecar,
        &arm_regions,
        &cascade_set,
        &snap,
        last_index,
        else_key,
        join,
        epoch,
    )?;
    branch_results.push(state);
    falls_through.push(falls);
    arm_lasts.push(last);

    // Schedule arm-conditional Frees for owners that diverge across
    // arms (Valid in some, Moved in others): for each Valid arm, anchor
    // a Free after its last instruction or at its empty exit — the
    // anchor's block membership gates it to the arm's path. An else-less
    // fallthrough needs the exit drop when another arm moves the owner:
    // the merged state is Moved, so the post-merge last-use pass skips it.
    {
        let is_tracked = |_own: &Ownership, owner: Owner| match owner.inst_value(w.flow) {
            Some(_) => true,
            None => match w.flow.place(owner.0) {
                ryo_core::flow::Place::Param { index, .. } => {
                    needs_tracking(w.regions.params()[*index as usize].ty, w.pool)
                }
                _ => false,
            },
        };
        let span_of = |_: &Ownership, owner: Owner| owner.span(w.flow, w.regions);
        let mut all_keys: HashSet<Owner> = branch_results
            .iter()
            .flat_map(|s| s.states.keys().copied())
            .collect();
        let mut all_keys: Vec<Owner> = all_keys.drain().collect();
        all_keys.sort_by_key(owner_sort_key);
        for owner in all_keys {
            if !is_tracked(own, owner) {
                continue;
            }
            let any_moved = branch_results.iter().zip(&falls_through).any(|(s, &ft)| {
                ft && matches!(s.states.get(&owner), Some(OwnerState::Moved { .. }))
            });
            if !any_moved {
                continue;
            }
            for (i, s) in branch_results.iter().enumerate() {
                if !falls_through[i] {
                    continue;
                }
                if !matches!(s.states.get(&owner), Some(OwnerState::Valid)) {
                    continue;
                }
                let position = match arm_lasts[i] {
                    Some(after) => DropPosition::AfterStep { inst: after },
                    None => {
                        let Some(&exit) = arm_regions[i].iter().rev().find(|&&block| {
                            matches!(w.flow.term(block), Terminator::Goto { target } if *target == join)
                        }) else {
                            continue;
                        };
                        DropPosition::PreTerminator { block: exit }
                    }
                };
                sidecar.drops.push(DropOp {
                    position,
                    target: owner.value(w.flow),
                    binding: None,
                    span: span_of(own, owner),
                });
            }
        }
    }

    // Saved home generations use displaced-generation state rather than
    // `BranchState.states`. Retaining arms need their own exact-generation
    // release even when another arm transfers the saved value.
    for read in (1..own.generation_at_read.len() as u32).map(ValueId::from_raw) {
        let Some(home) = w.flow.step_of(read).and_then(|step| step.facts.read) else {
            continue;
        };
        if Ownership::dense_get(&own.owner_at_read, read) != Some(Owner(home)) {
            continue;
        }
        let Some(generations) = own.saved_generations_at_operand(w.flow, read, Owner(home)) else {
            continue;
        };
        for generation in generations {
            let any_moved = branch_results
                .iter()
                .zip(&falls_through)
                .any(|(state, &ft)| {
                    ft && matches!(
                        state.displaced_generation_states.get(&generation),
                        Some(OwnerState::Moved { .. })
                    )
                });
            if !any_moved {
                continue;
            }
            for (index, state) in branch_results.iter().enumerate() {
                if !falls_through[index]
                    || !generation_established_on_arm(
                        w.flow,
                        generation,
                        state,
                        home,
                        &arm_regions[index],
                        fb,
                        &cascade_set,
                    )
                    || matches!(
                        state.displaced_generation_states.get(&generation),
                        Some(OwnerState::Moved { .. })
                    )
                {
                    continue;
                }
                let position = match arm_lasts[index] {
                    Some(after) => DropPosition::AfterStep { inst: after },
                    None => {
                        let Some(&exit) = arm_regions[index].iter().rev().find(|&&block| {
                            matches!(w.flow.term(block), Terminator::Goto { target } if *target == join)
                        }) else {
                            continue;
                        };
                        DropPosition::PreTerminator { block: exit }
                    }
                };
                if sidecar
                    .drops
                    .iter()
                    .any(|drop| drop.position == position && drop.target == generation)
                {
                    continue;
                }
                sidecar.drops.push(DropOp {
                    position,
                    target: generation,
                    binding: None,
                    span: w.regions.span(read),
                });
            }
        }
    }

    // Record which edges still carry the entry owner. When the replacement
    // is dead at the join, cleanup releases the entry owner on these edges.
    {
        let mut arm_states = Vec::with_capacity(branch_results.len());
        for (state, region) in branch_results.iter().zip(&arm_regions) {
            // A replacement before a return still displaces the original
            // owner. Only the unchanged arms that reach the join need an
            // exit drop here.
            let reseats =
                collect_arm_reseats(w.regions, w.pool, w.flow, region, &own.owner_at_write);
            let exits: Vec<_> = region
                .iter()
                .copied()
                .filter(|&block| matches!(w.flow.term(block), Terminator::Goto { target } if *target == join))
                .collect();
            arm_states.push((exits, state, reseats));
        }
        for (home, owner_pre) in &snap.current_owner {
            // Only tracked (Move-typed) locals need drops; Copy regions
            // have no buffer, and params are covered by the exit-time
            // param free. The home's own type decides (params'
            // home places are their own).
            let home_ty = match w.flow.place(*home) {
                ryo_core::flow::Place::Local { ty, .. } => *ty,
                ryo_core::flow::Place::Param { ty, .. } => *ty,
                _ => continue,
            };
            if !needs_tracking(home_ty, w.pool) {
                continue;
            }
            let mut reseat_owners = HashSet::new();
            let mut unchanged_exits = Vec::new();
            for (exits, state, writes) in &arm_states {
                let owner = state.current_owner.get(home).copied().unwrap_or(*owner_pre);
                if owner != *owner_pre {
                    reseat_owners.insert(owner);
                } else if let Some(owners) = writes.get(home) {
                    // A nested join can keep the entry owner even if one path
                    // replaces it. A write to this place makes the arm conditional.
                    reseat_owners.extend(owners);
                } else if matches!(state.states.get(owner_pre), Some(OwnerState::Valid)) {
                    unchanged_exits.extend(exits);
                }
            }
            // Dedup: loop-convergence re-walks revisit this if.
            if !reseat_owners.is_empty()
                && !unchanged_exits.is_empty()
                && !own
                    .reseat_drops
                    .iter()
                    .any(|d| d.if_stmt == if_inst && d.home == *home)
            {
                own.reseat_drops.push(ReseatDrop {
                    if_stmt: if_inst,
                    home: *home,
                    pre_owner: *owner_pre,
                    reseat_owners,
                    unchanged_exits,
                });
            }
        }
    }

    // `own` already holds the pre-if non-monotone fields (installed by
    // the last take_branch) — merge every arm's end state into them.
    own.merge_branches(branch_results, &falls_through);
    // P4 (final spec §3.2): a view whose last use is inside this if is
    // dead at the join on every path — prune it from the merged freeze
    // ranges.
    prune_branch_dead_projections(own, w.flow, &cascade_set);
    w.last_inst = Some(if_inst);
    Ok(Some(join))
}

fn generation_established_on_arm(
    flow: &Flow,
    generation: ValueId,
    state: &BranchState,
    home: PlaceId,
    arm_region: &[BlockId],
    cascade_entry: BlockId,
    cascade_blocks: &HashSet<BlockId>,
) -> bool {
    if state
        .current_generations
        .get(&home)
        .is_some_and(|current| current.contains(&generation))
        || generation.is_param()
    {
        return true;
    }
    let Some(block) = flow.step_block_of(generation) else {
        return false;
    };
    block == cascade_entry || !cascade_blocks.contains(&block) || arm_region.contains(&block)
}

/// Collect replacements by storage place, including writes in nested arms.
fn collect_arm_reseats(
    regions: &FlowRegions,
    pool: &InternPool,
    flow: &Flow,
    region: &[BlockId],
    write_owners: &HashMap<ValueId, Owner>,
) -> HashMap<PlaceId, Vec<Owner>> {
    let mut reseats = HashMap::<_, Vec<_>>::new();
    for &block in region {
        for step in flow.block_steps(block) {
            let Some(write) = step.facts.write else {
                continue;
            };
            if write.kind != WriteKind::Replace || regions.inst(step.inst).tag != TirTag::Assign {
                continue;
            }
            let value = regions.assign_view(step.inst).value;
            let self_alias = if value.is_param() {
                parameter_owner_place(flow, value) == Some(write.place)
            } else {
                regions.inst(value).tag == TirTag::Var
                    && flow
                        .step_of(value)
                        .is_some_and(|rhs| rhs.facts.read == Some(write.place))
            };
            if !needs_tracking(regions.ty(value), pool) || self_alias {
                continue;
            }
            if let Some(owner) = write_owners.get(&step.inst) {
                reseats.entry(write.place).or_default().push(*owner);
            }
        }
    }
    reseats
}

/// Seat the value `init` resolves to as the current owner of the
/// binding home place (the `VarDecl`/`Assign` step's write fact).
/// Ordinary producer initializers retain their expression-place identity.
/// Parameter-backed and self-home read initializers instead seat the
/// destination home, keeping the destination `Valid` without resurrecting
/// the consumed source. Free targets derived from either seat map through the
/// binding tables to the right home slot.
pub(crate) fn rebind_to_init(
    own: &mut Ownership,
    home: PlaceId,
    init: ValueId,
    write: ValueId,
    flow: &Flow,
) -> Owner {
    // A read whose source home is itself the live owner must seat a
    // distinct destination owner: revalidating the source home here would
    // undo the consume above. Other reads retain their generation identity.
    let read_seats_source_home = flow
        .step_of(init)
        .and_then(|step| step.facts.read)
        .is_some_and(|source| own.underlying_owner(init) == Owner(source));
    let owner = if parameter_owner_place(flow, init).is_some()
        || read_seats_source_home
        || saved_read_replaced(flow, init)
    {
        Owner(home)
    } else {
        match own.inst_place[init.index()] {
            Some(p) => Owner(p),
            None => Owner(UNTRACKED_PLACE),
        }
    };
    // The untracked sentinel never enters the lattice (nothing owns
    // it; stamping it Valid would put it in the exit-time passes).
    if owner.0 != UNTRACKED_PLACE {
        own.states.insert(owner, OwnerState::Valid);
    }
    own.current_owner.insert(home, owner);
    own.current_generations
        .insert(home, GenerationSet::from([write]));
    owner
}

/// True if `owner` is the value currently seated in an `inout str`
/// parameter's home place (escapes through the write-back pointer at
/// exit).
pub(crate) fn inout_escape_owner(own: &Ownership, owner: Owner) -> bool {
    own.inout_str_params
        .iter()
        .enumerate()
        .any(|(idx, inout)| *inout && own.current_owner.get(&own.param_places[idx]) == Some(&owner))
}
