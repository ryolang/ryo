//! Return-epilogue and exit-path free scheduling: the frees that fire
//! at early `return`s (anchored at the return statement — codegen emits
//! due Frees before every `return_`), plus the exit-free post-processing
//! passes — honored-reseat conversion, covered-later suppression,
//! displaced-exit-free retargeting, redundancy suppression, and the
//! exit-group dedup. Runs LAST in `analyze_function`, so every other
//! Free pass has populated the `drops` schedule and these passes can
//! dedup against it.

use super::FlowRegions;
use super::{
    DeadStoreAnalysis, HazardKind, Owner, Ownership, ancestor_branches_of, anchored_drops,
    defer_anchor_where, drop_anchor, indexed_anchored_drops,
};
use hashbrown::{HashMap, HashSet};
use ryo_core::flow::ValueId;
use ryo_core::flow::fire_points::{FirePoint, FirePoints, FireVerdict};
use ryo_core::flow::{BlockId, DropOp, DropPosition, Flow, SeatAnalysis, Terminator};
use ryo_core::ownership::FunctionSidecar;
use ryo_core::tir::TirTag;
use std::collections::BTreeSet;
/// Return epilogue: destroy locals still live at an early return.
/// Runs LAST so every other Free pass has populated the `drops`
/// schedule and we can dedup against it — a value is skipped when another
/// Free already fires on the return's path, or an unread dead-store drop
/// covers it. Revisit-read values use this epilogue because their
/// loop-exit drop cannot run on this path. Codegen emits due Frees before
/// every `return_`, so anchoring at the return statement itself fires
/// exactly on that exit path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn schedule_return_epilogue_frees(
    regions: &FlowRegions,
    flow: &Flow,
    own: &Ownership,
    dead_stores: &DeadStoreAnalysis,
    sidecar: &mut FunctionSidecar,
    order: &[u32],
    decl_of_init: &HashMap<ValueId, ValueId>,
    assign_value_of: &HashMap<ValueId, ValueId>,
    reassign_orders: &HashMap<ValueId, Vec<ValueId>>,
) {
    let mut epilogue_emitted: HashSet<(ValueId, ValueId)> = HashSet::new();
    let fire_points = FirePoints::new(flow);
    for (return_stmt, owners) in &own.return_epilogue {
        let path = ReturnPath::new(
            regions,
            flow,
            own,
            *return_stmt,
            decl_of_init,
            assign_value_of,
        );
        // Epilogue Frees decided for THIS return, staged before they
        // join the `drops` schedule. The binding-covering scan must see
        // them: two owners of the SAME binding live at one return use
        // the same current-home storage, so the first decision covers
        // the rest — but only if the scan can observe it.
        let mut staged: Vec<DropOp> = Vec::new();
        for owner in owners {
            let r = owner.value(flow);
            if !r.is_param()
                && dead_stores.is_pending(owner)
                && !dead_stores.reads_on_revisit(owner)
            {
                continue;
            }
            // A return that moves a binding's value hands the home
            // slot's content to the caller (sret / register copy). The
            // consume record names the owner the read resolved to —
            // under a first-wins loop/branch merge that is the
            // pre-reassign owner, while the buffer physically leaving
            // is a DIFFERENT, still-`Valid` owner of the same binding
            // (the in-loop reseated value). Destroying either here
            // frees the returned buffer: skip every owner of a binding
            // this return consumes.
            if path
                .binding_of(r)
                .is_some_and(|b| path.consumed_bindings.contains(&b))
            {
                continue;
            }
            if !epilogue_emitted.insert((*return_stmt, r)) {
                continue;
            }
            // A covering Free must fire on a path that REACHES this
            // return, at an anchor that CAN fire. A terminator jump
            // inside a traversed subtree (`return`/`break`/`continue`)
            // only services its own exit. A last-use drop inside this
            // return's operand fires only when its Flow point is before
            // the Return block, as for a match arm; a drop in the Return
            // block cannot sweep after the terminator.
            let covered = return_has_direct_covering_drop(
                regions,
                flow,
                sidecar,
                &fire_points,
                &path,
                *return_stmt,
                r,
            );
            if covered {
                continue;
            }
            // Superseded-by-reassign: the owner is a value of a binding
            // that an Assign BEFORE this return reseated away (to a
            // DIFFERENT value) on a path reaching the return. The Assign's
            // displacement Free covers that path; conditional reseat and
            // same-binding cleanup cover paths around it. A sibling-arm
            // Assign cannot reach this return and must not suppress its
            // epilogue. A reassign inside a loop the return sits outside of
            // does not count: a zero-iteration path skips it, so the owner
            // may still hold this value at the return. The
            // reassign's displacement Free (`free_on_reassign`) already
            // released this buffer at the store, so an epilogue Free
            // here would double-free it. Identity is by binding: a
            // same-named shadow's reassigns target a different binding
            // and must not suppress this owner's cleanup.
            let superseded = return_owner_was_superseded(
                flow,
                own,
                &path,
                order,
                *return_stmt,
                r,
                reassign_orders,
            );
            if superseded {
                continue;
            }
            // Two current-home releases of one binding free the same
            // runtime buffer. A release is covered when an on-path Free
            // targets another value of the SAME binding and anchors
            // after that binding's LAST reassign: whatever the binding
            // holds at the return is exactly what that Free released.
            // Identity is the declaring VarDecl (never the name): a
            // same-named shadow has a different home slot.
            if let Some(binding) = path.binding_of(r) {
                // Covered only when the covering Free anchors after
                // EVERY reassign of the binding — otherwise the return
                // may hold a value the covering Free did not release.
                let covers = |fp: &DropOp| {
                    path.binding_of(fp.target) == Some(binding)
                        && reassign_orders.get(&binding).is_some_and(|v| {
                            !v.is_empty()
                                && v.iter()
                                    .all(|&rr| anchored_after(regions, order, drop_anchor(fp), rr))
                        })
                };
                // Staged epilogue Frees (anchored at THIS return) skip
                // the on-path / terminator gates: they are on this
                // return by construction and Return-anchored epilogue
                // Frees do fire (codegen emits them before the
                // terminator). Schedule frees must pass the gates —
                // an anchor inside this return's own operand subtree
                // or on a different exit never fires here.
                let binding_covered = anchored_drops(sidecar).any(|fp| {
                    path.on_path.contains(&drop_anchor(fp))
                        && !path.ancestors.contains(&drop_anchor(fp))
                        && drop_fires_on_return_path(
                            regions,
                            flow,
                            &fire_points,
                            &path,
                            *return_stmt,
                            fp,
                        )
                        && covers(fp)
                }) || staged.iter().any(covers);
                if binding_covered {
                    continue;
                }
            }
            staged.push(DropOp {
                position: DropPosition::AfterStep { inst: *return_stmt },
                target: r,
                binding: None,
                span: regions.span(*return_stmt),
            });
        }
        sidecar.drops.append(&mut staged);
    }
}

/// Facts used to decide whether an existing Free covers one return path.
struct ReturnPath<'a> {
    on_path: HashSet<ValueId>,
    ancestors: HashSet<ValueId>,
    consumed_bindings: HashSet<ValueId>,
    return_block: Option<BlockId>,
    flow: &'a Flow,
    decl_of_init: &'a HashMap<ValueId, ValueId>,
    assign_value_of: &'a HashMap<ValueId, ValueId>,
}

impl<'a> ReturnPath<'a> {
    fn new(
        regions: &FlowRegions,
        flow: &'a Flow,
        own: &Ownership,
        return_stmt: ValueId,
        decl_of_init: &'a HashMap<ValueId, ValueId>,
        assign_value_of: &'a HashMap<ValueId, ValueId>,
    ) -> Self {
        let mut on_path = regions.path_to(return_stmt);
        // Include value-match arms that execute before the Return terminator.
        regions.collect(return_stmt, &mut on_path);
        for ancestor in regions.ancestors(return_stmt) {
            if regions.inst(ancestor).tag == TirTag::Match {
                regions.collect(ancestor, &mut on_path);
            }
        }
        let ancestors = ancestor_branches_of(regions, return_stmt)
            .into_iter()
            .collect();
        let binding_of = |t: ValueId| {
            flow.local_of_decl(t)
                .map(|_| t)
                .or_else(|| decl_of_init.get(&t).copied())
                .or_else(|| assign_value_of.get(&t).copied())
        };
        let consumed_bindings = own
            .owner_hazards
            .iter()
            .filter(|&&(_, site, _)| site == return_stmt)
            .filter_map(|&(owner, _, _)| binding_of(owner.value(flow)))
            .collect();
        Self {
            on_path,
            ancestors,
            consumed_bindings,
            return_block: flow.term_block_of(return_stmt),
            flow,
            decl_of_init,
            assign_value_of,
        }
    }

    fn binding_of(&self, value: ValueId) -> Option<ValueId> {
        self.flow
            .local_of_decl(value)
            .map(|_| value)
            .or_else(|| self.decl_of_init.get(&value).copied())
            .or_else(|| self.assign_value_of.get(&value).copied())
    }
}

fn return_block_reachable(flow: &Flow, start: BlockId, target: BlockId) -> bool {
    let mut seen = HashSet::new();
    let mut pending = vec![start];
    while let Some(block) = pending.pop() {
        if block == target {
            return true;
        }
        if seen.insert(block) {
            pending.extend_from_slice(flow.successors(block));
        }
    }
    false
}

fn exact_single_point(verdict: FireVerdict) -> Option<FirePoint> {
    match verdict {
        FireVerdict::Resolved(point) => Some(point),
        FireVerdict::ResolvedPerArm(points) if points.len() == 1 => points.first().copied(),
        _ => None,
    }
}

pub(crate) fn every_path_passes_through(flow: &Flow, start: BlockId, target: BlockId) -> bool {
    let mut seen = HashSet::new();
    let mut pending = vec![start];
    while let Some(block) = pending.pop() {
        if block == target || !seen.insert(block) {
            continue;
        }
        let successors = flow.successors(block);
        if successors.is_empty() {
            if !matches!(
                flow.term(block),
                Terminator::Call { .. } | Terminator::Unreachable
            ) {
                return false;
            }
            continue;
        }
        pending.extend_from_slice(successors);
    }
    true
}

fn path_avoids_block(flow: &Flow, start: BlockId, target: BlockId, blocked: BlockId) -> bool {
    let mut seen = HashSet::new();
    let mut pending = vec![start];
    while let Some(block) = pending.pop() {
        if block == target {
            return true;
        }
        if block != blocked && seen.insert(block) {
            pending.extend_from_slice(flow.successors(block));
        }
    }
    false
}

enum PriorCoverage {
    Uncovered,
    SkipCandidate,
    Replace(usize),
}

fn candidate_covers_prior_on_all_paths(
    flow: &Flow,
    seats: &SeatAnalysis,
    existing: FirePoint,
    point: FirePoint,
    prior_generations: &BTreeSet<ValueId>,
    candidate: &DropOp,
) -> Result<bool, String> {
    if existing.block == point.block {
        return Ok(existing.ordinal < point.ordinal);
    }
    let Some(home) = candidate.binding else {
        return Ok(false);
    };
    let mut seen = HashSet::new();
    let mut pending = vec![existing.block];
    while let Some(block) = pending.pop() {
        if block == point.block || !seen.insert(block) {
            continue;
        }
        for &successor in flow.successors(block) {
            if successor == point.block {
                continue;
            }
            if flow.successors(successor).is_empty() {
                if matches!(
                    flow.term(successor),
                    Terminator::Return { .. } | Terminator::ReturnVoid
                ) {
                    let edge = if flow.predecessors(successor).len() == 1 {
                        FirePoint {
                            block: successor,
                            ordinal: flow.block_steps(successor).len() as u32,
                        }
                    } else {
                        FirePoint {
                            block,
                            ordinal: flow.block_steps(block).len() as u32,
                        }
                    };
                    let generations = seats.current_generations_at(edge, home)?;
                    if !generations.is_disjoint(prior_generations) {
                        return Ok(false);
                    }
                }
                continue;
            }
            pending.push(successor);
        }
    }
    Ok(true)
}

fn prior_release_coverage(
    flow: &Flow,
    fire_points: &FirePoints,
    seats: &SeatAnalysis,
    exit: BlockId,
    point: FirePoint,
    drops: &[DropOp],
    candidate: &DropOp,
) -> Result<PriorCoverage, String> {
    let Some(home) = candidate.binding else {
        return Ok(PriorCoverage::Uncovered);
    };
    let candidate_generations = seats.release_generations_at(point, home, candidate)?;
    if candidate_generations.is_empty() {
        return Ok(PriorCoverage::Uncovered);
    }
    for (index, drop) in drops.iter().enumerate() {
        let Some(existing) = exact_single_point(fire_points.resolve(drop.position)) else {
            continue;
        };
        let covers_path = if existing.block == point.block {
            existing.ordinal < point.ordinal
        } else {
            return_block_reachable(flow, existing.block, point.block)
                && !path_avoids_block(flow, exit, point.block, existing.block)
        };
        if !covers_path {
            continue;
        }
        let released = seats.release_generations_at(existing, home, drop)?;
        if released != candidate_generations {
            continue;
        }
        let replace = candidate_covers_prior_on_all_paths(
            flow, seats, existing, point, &released, candidate,
        )?;
        if replace {
            return Ok(PriorCoverage::Replace(index));
        }
        return Ok(PriorCoverage::SkipCandidate);
    }
    Ok(PriorCoverage::Uncovered)
}

fn drop_precedes_return(
    flow: &Flow,
    fire_points: &FirePoints,
    drop: &DropOp,
    return_block: BlockId,
) -> bool {
    let reaches_return = |point: ryo_core::flow::fire_points::FirePoint| {
        point.block != return_block && return_block_reachable(flow, point.block, return_block)
    };
    match fire_points.resolve(drop.position) {
        FireVerdict::Resolved(point) | FireVerdict::NonExact(point) => reaches_return(point),
        FireVerdict::ResolvedPerArm(points) => points.into_iter().any(reaches_return),
        FireVerdict::Unresolved => false,
    }
}

fn drop_fires_on_return_path(
    regions: &FlowRegions,
    flow: &Flow,
    fire_points: &FirePoints,
    path: &ReturnPath<'_>,
    return_stmt: ValueId,
    drop: &DropOp,
) -> bool {
    let anchor = drop_anchor(drop);
    let reaches_return = flow
        .step_block_of(anchor)
        .or_else(|| flow.term_block_of(anchor))
        .is_some_and(|anchor_block| {
            path.return_block.is_some_and(|return_block| {
                anchor_block == return_block
                    || return_block_reachable(flow, anchor_block, return_block)
            })
        });
    if !reaches_return {
        return false;
    }
    if matches!(
        regions.inst(anchor).tag,
        TirTag::Return | TirTag::ReturnVoid | TirTag::Break | TirTag::Continue
    ) {
        return false;
    }
    if !regions.contains(return_stmt, anchor) {
        return true;
    }
    path.return_block
        .is_some_and(|return_block| drop_precedes_return(flow, fire_points, drop, return_block))
}

fn return_has_direct_covering_drop(
    regions: &FlowRegions,
    flow: &Flow,
    sidecar: &FunctionSidecar,
    fire_points: &FirePoints,
    path: &ReturnPath<'_>,
    return_stmt: ValueId,
    owner: ValueId,
) -> bool {
    anchored_drops(sidecar).any(|drop| {
        let anchor = drop_anchor(drop);
        let match_payload_drop = !owner.is_param()
            && regions.inst(owner).tag == TirTag::FieldAccess
            && path.return_block.is_some_and(|return_block| {
                drop_precedes_return(flow, fire_points, drop, return_block)
            });
        let reaches_return = flow
            .step_block_of(anchor)
            .or_else(|| flow.term_block_of(anchor))
            .is_some_and(|anchor_block| {
                path.return_block.is_some_and(|return_block| {
                    anchor_block == return_block
                        || return_block_reachable(flow, anchor_block, return_block)
                })
            });
        drop.target == owner
            && (path.on_path.contains(&anchor) || match_payload_drop)
            && !path.ancestors.contains(&anchor)
            && (match_payload_drop || reaches_return)
            && (anchor == return_stmt
                || drop_fires_on_return_path(regions, flow, fire_points, path, return_stmt, drop))
    })
}

fn return_owner_was_superseded(
    flow: &Flow,
    own: &Ownership,
    path: &ReturnPath<'_>,
    order: &[u32],
    return_stmt: ValueId,
    owner: ValueId,
    reassign_orders: &HashMap<ValueId, Vec<ValueId>>,
) -> bool {
    let return_loops: Vec<ValueId> = own
        .loop_nesting
        .ancestors_innermost_first(return_stmt)
        .collect();
    let can_reach_return = |assign: ValueId| {
        let reaches_return = flow.step_block_of(assign).is_some_and(|assign_block| {
            path.return_block.is_some_and(|return_block| {
                assign_block == return_block
                    || return_block_reachable(flow, assign_block, return_block)
            })
        });
        path.on_path.contains(&assign)
            && reaches_return
            && !own
                .loop_nesting
                .ancestors_innermost_first(assign)
                .any(|loop_ref| !return_loops.contains(&loop_ref))
    };
    path.binding_of(owner).is_some_and(|binding| {
        reassign_orders.get(&binding).is_some_and(|assigns| {
            assigns.iter().any(|&assign| {
                order[assign.index()] < order[return_stmt.index()]
                    && (owner.is_param() || order[owner.index()] < order[assign.index()])
                    && can_reach_return(assign)
                    && flow.values().assign_view(assign).value != owner
            })
        })
    })
}

/// Reassign points per BINDING, displacement-only reassign points, plus
/// owner-value → binding maps (see the helpers for what the suppressions
/// below use them). A binding is identified by its declaring `VarDecl`'s
/// `ValueId` (or a param's virtual ref) — never by name: one name can
/// denote several bindings (`mut` shadow, sibling scopes), and name-keyed
/// grouping let a shadow's reassigns suppress the outer binding's cleanup.
type BindingValueMaps = (
    HashMap<ValueId, Vec<ValueId>>,
    HashMap<ValueId, Vec<ValueId>>,
    HashMap<ValueId, ValueId>,
    HashMap<ValueId, ValueId>,
);

/// Maps built by [`binding_value_maps`]: all reassign points per binding,
/// the displacement-only subset, VarDecl-init → declaring inst, and
/// Assign-value → binding. The full lineage drives current-home cleanup in
/// every build mode; displacement records identify releases at stores.
/// Grouping is by lexical binding (the walk-recorded
/// `sidecar.assign_binding` / the declaring VarDecl), NOT by name: a
/// same-named shadow's reassigns must not enter the outer binding's
/// reassign set — anchored after the outer owner's last use, they
/// suppressed the outer owner's only Free and leaked the outer buffer
/// on every path where the outer reassign did not run.
pub(crate) fn binding_value_maps(
    regions: &FlowRegions,
    sidecar: &FunctionSidecar,
    order: &[u32],
) -> BindingValueMaps {
    let mut reassign_orders: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    let mut displacement_orders: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for (slot, bound) in sidecar.assign_binding.iter().enumerate() {
        let Some(binding) = *bound else { continue };
        let r = ValueId::from_raw(slot as u32);
        if regions.inst(r).tag != TirTag::Assign {
            continue;
        }
        reassign_orders.entry(binding).or_default().push(r);
        if sidecar.free_on_reassign[slot].is_some() && order[r.index()] != 0 {
            displacement_orders.entry(binding).or_default().push(r);
        }
    }
    // VarDecl init value → the declaring instruction (that VarDecl IS
    // the binding's identity).
    let mut decl_of_init: HashMap<ValueId, ValueId> = HashMap::new();
    // Assign value → the binding the Assign targeted (recorded by the
    // walk), same purpose for reseated regions.
    let mut assign_value_of: HashMap<ValueId, ValueId> = HashMap::new();
    for (r, inst) in regions.iter().enumerate().skip(1) {
        if inst.tag == TirTag::VarDecl {
            let rr = ValueId::from_raw(r as u32);
            let view = regions.var_decl_view(rr);
            decl_of_init.entry(view.initializer).or_insert(rr);
        } else if inst.tag == TirTag::Assign {
            let Some(binding) = sidecar.assign_binding[r] else {
                continue;
            };
            let view = regions.assign_view(ValueId::from_raw(r as u32));
            assign_value_of.entry(view.value).or_insert(binding);
        }
    }
    (
        reassign_orders,
        displacement_orders,
        decl_of_init,
        assign_value_of,
    )
}

/// Replace join drops with releases on the edges that still carry the
/// original owner. A pending dead store must match both the storage
/// place and the replacement owner. This keeps cleanup for a shadow
/// independent of cleanup for the outer binding.
pub(crate) fn convert_honored_reseat_drops(
    regions: &FlowRegions,
    own: &Ownership,
    dead_stores: &DeadStoreAnalysis,
    flow: &Flow,
    sidecar: &mut FunctionSidecar,
    decl_of_init: &HashMap<ValueId, ValueId>,
    assign_value_of: &HashMap<ValueId, ValueId>,
) {
    let binding_of_owner = |o: &Owner| -> Option<ValueId> {
        if let ryo_core::flow::Place::Local { decl, .. } = flow.place(o.0) {
            return Some(*decl);
        }
        match o.inst_value(flow) {
            Some(r) => decl_of_init.get(&r).or(assign_value_of.get(&r)).copied(),
            None => None,
        }
    };
    let mut honored: HashSet<usize> = HashSet::new();
    for (owner, (_, _, _, home)) in dead_stores.pending() {
        for (idx, drop) in own.reseat_drops.iter().enumerate() {
            if drop.home == *home && drop.reseat_owners.contains(owner) {
                match (binding_of_owner(&drop.pre_owner), binding_of_owner(owner)) {
                    (Some(pre_binding), Some(owner_binding)) if pre_binding == owner_binding => {
                        honored.insert(idx);
                    }
                    _ => {}
                }
            }
        }
    }
    // Sorted iteration for deterministic sidecar emission order.
    let mut honored: Vec<usize> = honored.into_iter().collect();
    honored.sort_unstable();
    // Honored records take over cleanup on every path: untouched arms receive
    // drops before they jump to the join. Reseated arms consume or displace
    // the old value and clean up the new value independently. Remove overlapping
    // merge and untouched-arm releases before appending their replacements.
    let superseded_merge_drops: HashSet<(ValueId, ValueId)> = honored
        .iter()
        .map(|&idx| {
            let drop = &own.reseat_drops[idx];
            (drop.pre_owner.value(flow), drop.if_stmt)
        })
        .collect();
    let superseded_untouched_drops: HashSet<(ValueId, DropPosition)> = honored
        .iter()
        .flat_map(|&idx| {
            let drop = &own.reseat_drops[idx];
            drop.unchanged_exits.iter().map(move |&block| {
                (
                    drop.pre_owner.value(flow),
                    DropPosition::PreTerminator { block },
                )
            })
        })
        .collect();
    sidecar.drops.retain(|existing| {
        !matches!(existing.position, DropPosition::AfterStep { inst } if superseded_merge_drops.contains(&(existing.target, inst)))
            && !superseded_untouched_drops
                .contains(&(existing.target, existing.position))
    });
    for idx in honored {
        let drop = &own.reseat_drops[idx];
        let target = drop.pre_owner.value(flow);
        let span = match drop.pre_owner.inst_value(flow) {
            Some(r) => regions.span(r),
            None => regions.span(drop.if_stmt),
        };
        for &block in &drop.unchanged_exits {
            sidecar.drops.push(DropOp {
                position: DropPosition::PreTerminator { block },
                target,
                binding: Some(drop.home),
                span,
            });
        }
    }
}

fn suppress_exit_frees_covered_later(
    regions: &FlowRegions,
    order: &[u32],
    sidecar: &FunctionSidecar,
    candidates: &[(usize, ValueId, ValueId)],
    binding_of: &impl Fn(ValueId) -> Option<ValueId>,
    drop: &mut HashSet<usize>,
) {
    // An exit Free covered by a same-binding Free anchored strictly
    // after the exit is redundant on every path. The covering anchor
    // must lie outside the exit's subtree: an anchor inside it fires
    // only on paths that reach it, so it cannot cover skipped arms or
    // zero-iteration loops.
    for &(i, after, binding) in candidates {
        let covered = indexed_anchored_drops(sidecar).any(|(j, fp2)| {
            j != i
                && !drop.contains(&j)
                && !matches!(
                    regions.inst(drop_anchor(fp2)).tag,
                    TirTag::Return | TirTag::ReturnVoid | TirTag::Break | TirTag::Continue
                )
                && binding_of(fp2.target) == Some(binding)
                && !regions.contains(after, drop_anchor(fp2))
                && anchored_after(regions, order, drop_anchor(fp2), after)
        });
        if covered {
            drop.insert(i);
        }
    }
}

fn use_current_home_after_displacement(
    flow: &Flow,
    order: &[u32],
    sidecar: &mut FunctionSidecar,
    decl_of_init: &HashMap<ValueId, ValueId>,
    assign_value_of: &HashMap<ValueId, ValueId>,
    reassign_orders: &HashMap<ValueId, Vec<ValueId>>,
    drop: &mut HashSet<usize>,
) {
    let binding_of = |t: ValueId| decl_of_init.get(&t).or(assign_value_of.get(&t)).copied();
    let displaced_targets: HashSet<ValueId> =
        sidecar.free_on_reassign.iter().flatten().copied().collect();
    let fire_points = FirePoints::new(flow);
    let mut analysis = None;
    for i in 0..sidecar.drops.len() {
        if drop.contains(&i) {
            continue;
        }
        let fp = &sidecar.drops[i];
        let Some(anchor) = fp.position.anchor_inst() else {
            continue;
        };
        let Some(binding) = binding_of(fp.target) else {
            continue;
        };
        if !displaced_targets.contains(&fp.target) {
            continue;
        }
        let displaced_before = reassign_orders.get(&binding).is_some_and(|assigns| {
            assigns
                .iter()
                .any(|&r| order[r.index()] < order[anchor.index()])
        });
        if !displaced_before {
            continue;
        }
        let home = flow.local_of_decl(binding).or_else(|| {
            let index = binding.as_param_index()?;
            flow.places
                .iter()
                .position(|place| {
                    matches!(place, ryo_core::flow::Place::Param { index: candidate, .. } if *candidate == index)
                })
                .map(|index| ryo_core::flow::PlaceId(index as u32))
        });
        let redundant_at_anchor = indexed_anchored_drops(sidecar).any(|(j, fp2)| {
            j != i
                && !drop.contains(&j)
                && drop_anchor(fp2) == anchor
                && binding_of(fp2.target) == Some(binding)
        });
        if redundant_at_anchor {
            drop.insert(i);
        } else if let Some(home) = home {
            if analysis.is_none() {
                analysis = SeatAnalysis::analyze(flow, sidecar).ok();
            }
            if analysis.as_ref().is_some_and(|analysis| {
                exact_target_has_other_home(analysis, &fire_points, &sidecar.drops[i], home)
            }) {
                continue;
            }
            sidecar.drops[i].binding = Some(home);
        }
    }
}

/// Suppress branch-exit releases covered by a later release of the same
/// binding, and deduplicate releases sharing one binding and exit anchor.
/// A later anchor must be outside the exit's subtree so it covers skipped
/// arms and zero-iteration paths. Current-home canonicalization below
/// selects the generation physically present at each exit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn suppress_redundant_exit_frees(
    regions: &FlowRegions,
    flow: &Flow,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
    order: &[u32],
    decl_of_init: &HashMap<ValueId, ValueId>,
    assign_value_of: &HashMap<ValueId, ValueId>,
    reassign_orders: &HashMap<ValueId, Vec<ValueId>>,
) {
    let binding_of = |t: ValueId| decl_of_init.get(&t).or(assign_value_of.get(&t)).copied();
    let is_exit_anchor = |after: ValueId, target: ValueId| {
        matches!(
            regions.inst(after).tag,
            TirTag::IfStmt | TirTag::Match | TirTag::WhileLoop | TirTag::ForRange
        ) && regions.contains(after, target)
    };
    // Exit-anchored Frees of named binding regions, in schedule order.
    let candidates: Vec<(usize, ValueId, ValueId)> = indexed_anchored_drops(sidecar)
        .filter(|(_, fp)| is_exit_anchor(drop_anchor(fp), fp.target))
        .filter_map(|(i, fp)| binding_of(fp.target).map(|b| (i, drop_anchor(fp), b)))
        .collect();

    let mut drop: HashSet<usize> = HashSet::new();
    suppress_exit_frees_covered_later(regions, order, sidecar, &candidates, &binding_of, &mut drop);
    // A release whose target was displaced before the exit must release
    // the home's current generation, unless a same-binding release at the
    // same anchor already covers it.
    use_current_home_after_displacement(
        flow,
        order,
        sidecar,
        decl_of_init,
        assign_value_of,
        reassign_orders,
        &mut drop,
    );
    deduplicate_exit_free_groups(sidecar, &candidates, &mut drop);
    canonicalize_current_home_releases(
        regions,
        flow,
        own,
        order,
        sidecar,
        decl_of_init,
        assign_value_of,
        reassign_orders,
    );
}

fn exact_target_unique_binding_home(
    analysis: &SeatAnalysis,
    fire_points: &FirePoints,
    drop: &DropOp,
) -> Option<ryo_core::flow::PlaceId> {
    let point = exact_single_point(fire_points.resolve(drop.position))?;
    let mut exact = *drop;
    exact.binding = None;
    let mut storages = analysis.storage_options_at(point, &exact).ok()?.into_iter();
    let home = storages.next().and_then(|storage| match storage {
        Some(ryo_core::flow::cleanup::ReleaseStorage::Binding(home)) => Some(home),
        _ => None,
    })?;
    storages
        .all(|storage| {
            matches!(
                storage,
                Some(ryo_core::flow::cleanup::ReleaseStorage::Binding(other)) if other == home
            )
        })
        .then_some(home)
}

fn exact_target_has_other_home(
    analysis: &SeatAnalysis,
    fire_points: &FirePoints,
    drop: &DropOp,
    home: ryo_core::flow::PlaceId,
) -> bool {
    let Some(point) = exact_single_point(fire_points.resolve(drop.position)) else {
        return true;
    };
    let mut exact = *drop;
    exact.binding = None;
    match analysis.storage_options_at(point, &exact) {
        Ok(options) => options.into_iter().flatten().any(|storage| match storage {
            ryo_core::flow::cleanup::ReleaseStorage::Binding(other) => other != home,
            ryo_core::flow::cleanup::ReleaseStorage::Value(_) => true,
        }),
        Err(_) => true,
    }
}

fn is_saved_generation(
    own: &Ownership,
    flow: &Flow,
    home: ryo_core::flow::PlaceId,
    target: ValueId,
) -> bool {
    own.generation_at_read
        .iter()
        .enumerate()
        .skip(1)
        .any(|(index, generations)| {
            if !generations
                .as_ref()
                .is_some_and(|generations| generations.contains(&target))
            {
                return false;
            }
            let read = ValueId::from_raw(index as u32);
            flow.step_of(read).and_then(|step| step.facts.read) == Some(home)
        })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn canonicalize_current_home_releases(
    regions: &FlowRegions,
    flow: &Flow,
    own: &Ownership,
    order: &[u32],
    sidecar: &mut FunctionSidecar,
    decl_of_init: &HashMap<ValueId, ValueId>,
    assign_value_of: &HashMap<ValueId, ValueId>,
    reassign_orders: &HashMap<ValueId, Vec<ValueId>>,
) {
    let binding_of = |target: ValueId| {
        flow.local_of_decl(target)
            .map(|_| target)
            .or_else(|| decl_of_init.get(&target).copied())
            .or_else(|| assign_value_of.get(&target).copied())
    };
    let home_of = |binding: ValueId| {
        flow.local_of_decl(binding).or_else(|| {
            let index = binding.as_param_index()?;
            flow.places
                .iter()
                .position(|place| {
                    matches!(place, ryo_core::flow::Place::Param { index: candidate, .. } if *candidate == index)
                })
                .map(|index| ryo_core::flow::PlaceId(index as u32))
        })
    };
    let mut covered_jumps = HashSet::new();
    for (index, drop) in sidecar.drops.iter().enumerate() {
        let Some(anchor) = drop.position.anchor_inst() else {
            continue;
        };
        if !matches!(regions.inst(anchor).tag, TirTag::Break | TirTag::Continue) {
            continue;
        }
        let Some(binding) = binding_of(drop.target) else {
            continue;
        };
        let Some(loop_inst) = regions.innermost_loop_of(anchor) else {
            continue;
        };
        let covered = sidecar.drops.iter().any(|later| {
            let Some(later_anchor) = later.position.anchor_inst() else {
                return false;
            };
            binding_of(later.target) == Some(binding)
                && !matches!(
                    regions.inst(later_anchor).tag,
                    TirTag::Break | TirTag::Continue
                )
                && !regions.contains(loop_inst, later_anchor)
                && anchored_after(regions, order, later_anchor, anchor)
                && flow
                    .step_block_of(anchor)
                    .or_else(|| flow.term_block_of(anchor))
                    .zip(
                        flow.step_block_of(later_anchor)
                            .or_else(|| flow.term_block_of(later_anchor)),
                    )
                    .is_some_and(|(jump_block, later_block)| {
                        every_path_passes_through(flow, jump_block, later_block)
                    })
        });
        if covered {
            covered_jumps.insert(index);
        }
    }
    if !covered_jumps.is_empty() {
        let mut index = 0;
        sidecar.drops.retain(|_| {
            let keep = !covered_jumps.contains(&index);
            index += 1;
            keep
        });
    }
    let mut groups: HashMap<(ValueId, ValueId), Vec<usize>> = HashMap::new();
    for (index, drop) in sidecar.drops.iter().enumerate() {
        let Some(anchor) = drop.position.anchor_inst() else {
            continue;
        };
        if matches!(regions.inst(anchor).tag, TirTag::Break | TirTag::Continue) {
            continue;
        }
        let Some(binding) = binding_of(drop.target) else {
            continue;
        };
        let anchor_block = flow
            .step_block_of(anchor)
            .or_else(|| flow.term_block_of(anchor));
        if !reassign_orders.get(&binding).is_some_and(|assigns| {
            assigns.iter().any(|&assign| {
                anchored_after(regions, order, anchor, assign)
                    || flow.step_block_of(assign).is_some_and(|assign_block| {
                        anchor_block.is_some_and(|anchor_block| {
                            assign_block != anchor_block
                                && return_block_reachable(flow, assign_block, anchor_block)
                        })
                    })
            })
        }) {
            continue;
        }
        groups.entry((binding, anchor)).or_default().push(index);
    }
    let mut keys: Vec<_> = groups.keys().copied().collect();
    keys.sort_by_key(|&(binding, anchor)| (binding.raw(), anchor.raw()));
    let mut remove = HashSet::new();
    let fire_points = FirePoints::new(flow);
    let mut analysis = None;
    for (binding, anchor) in keys {
        let members = &groups[&(binding, anchor)];
        let Some(home) = home_of(binding) else {
            continue;
        };
        let returns_home = flow.values().inst(anchor).tag == TirTag::Return
            && match flow.values().inst(anchor).data {
                ryo_core::tir::TirData::UnOp(value) => flow
                    .step_of(value)
                    .and_then(|step| step.facts.read)
                    .is_some_and(|read| read == home),
                _ => false,
            };
        if returns_home {
            continue;
        }
        if analysis.is_none() {
            analysis = SeatAnalysis::analyze(flow, sidecar).ok();
        }
        let keep = members[0];
        if is_saved_generation(own, flow, home, sidecar.drops[keep].target) {
            continue;
        }
        if let Some(unique_home) = analysis.as_ref().and_then(|analysis| {
            exact_target_unique_binding_home(analysis, &fire_points, &sidecar.drops[keep])
        }) {
            if members.iter().all(|&index| {
                analysis.as_ref().and_then(|analysis| {
                    exact_target_unique_binding_home(analysis, &fire_points, &sidecar.drops[index])
                }) == Some(unique_home)
            }) {
                sidecar.drops[keep].binding = Some(unique_home);
                remove.extend(members.iter().skip(1).copied());
            }
            continue;
        }
        if analysis.as_ref().is_some_and(|analysis| {
            exact_target_has_other_home(analysis, &fire_points, &sidecar.drops[keep], home)
        }) {
            continue;
        }
        sidecar.drops[keep].binding = Some(home);
        remove.extend(members.iter().skip(1).copied());
    }
    if !remove.is_empty() {
        let mut index = 0;
        sidecar.drops.retain(|_| {
            let keep = !remove.contains(&index);
            index += 1;
            keep
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn schedule_unchanged_reseat_frees(
    regions: &FlowRegions,
    flow: &Flow,
    own: &Ownership,
    projections_of: &HashMap<Owner, Vec<ValueId>>,
    last_use: &HashMap<ValueId, ValueId>,
    order: &[u32],
    sidecar: &mut FunctionSidecar,
    decl_of_init: &HashMap<ValueId, ValueId>,
    assign_value_of: &HashMap<ValueId, ValueId>,
) -> Result<(), String> {
    let binding_of = |target: ValueId| {
        flow.local_of_decl(target)
            .map(|_| target)
            .or_else(|| decl_of_init.get(&target).copied())
            .or_else(|| assign_value_of.get(&target).copied())
    };
    let mut additions = Vec::new();
    let mut seen = HashSet::new();
    let fire_points = FirePoints::new(flow);
    let mut seats = None;
    for reseat in &own.reseat_drops {
        let Some(binding) = binding_of(reseat.pre_owner.value(flow)) else {
            continue;
        };
        let home = reseat.home;
        if !sidecar
            .free_on_reassign
            .iter()
            .flatten()
            .any(|&target| binding_of(target) == Some(binding))
        {
            continue;
        }
        for &exit in &reseat.unchanged_exits {
            let last_read = flow
                .steps
                .iter()
                .filter(|step| step.facts.read == Some(home))
                .filter(|step| {
                    Ownership::dense_get(&own.owner_at_read, step.inst) == Some(reseat.pre_owner)
                })
                .filter(|step| {
                    flow.step_block_of(step.inst)
                        .is_some_and(|read_block| return_block_reachable(flow, exit, read_block))
                })
                .max_by_key(|step| order[step.inst.index()]);
            let anchor = last_read.map(|read| {
                defer_anchor_where(
                    read.inst,
                    &reseat.pre_owner,
                    projections_of,
                    last_use,
                    &own.view_last_use,
                    order,
                    |read| {
                        flow.step_block_of(read)
                            .or_else(|| flow.term_block_of(read))
                            .is_some_and(|block| return_block_reachable(flow, exit, block))
                    },
                )
            });
            let position = match anchor {
                Some(anchor) => DropPosition::AfterStep { inst: anchor },
                None => DropPosition::PreTerminator { block: exit },
            };
            let candidate = DropOp {
                position,
                target: binding,
                binding: Some(home),
                span: anchor
                    .map(|anchor| regions.span(anchor))
                    .unwrap_or_else(|| reseat.pre_owner.span(flow, regions)),
            };
            let FireVerdict::Resolved(point) = fire_points.resolve(position) else {
                continue;
            };
            if !seen.insert((binding, point)) {
                continue;
            }
            if sidecar.drops.iter().any(|drop| {
                binding_of(drop.target) == Some(binding)
                    && exact_single_point(fire_points.resolve(drop.position)) == Some(point)
            }) {
                continue;
            }
            let pre_value = reseat.pre_owner.value(flow);
            let original_initializer = (pre_value == binding
                && flow.local_of_decl(binding).is_some())
            .then(|| regions.var_decl_view(binding).initializer);
            let covered_later = sidecar.drops.iter().any(|drop| {
                if drop.target != pre_value
                    && Some(drop.target) != original_initializer
                    && drop.binding != Some(home)
                {
                    return false;
                }
                let Some(existing) = exact_single_point(fire_points.resolve(drop.position)) else {
                    return false;
                };
                if existing.block == point.block {
                    return existing.ordinal > point.ordinal;
                }
                return_block_reachable(flow, point.block, existing.block)
                    && every_path_passes_through(flow, point.block, existing.block)
            });
            if covered_later {
                continue;
            }
            let transferred = own.owner_hazards.iter().any(|(owner, site, kind)| {
                if *kind != HazardKind::Move || binding_of(owner.value(flow)) != Some(binding) {
                    return false;
                }
                match anchor {
                    Some(anchor) => anchored_after(regions, order, *site, anchor),
                    None => flow
                        .step_block_of(*site)
                        .is_some_and(|site_block| return_block_reachable(flow, exit, site_block)),
                }
            });
            if transferred {
                continue;
            }
            let mut replace_prior = None;
            if !sidecar.drops.is_empty() {
                let analysis = match &seats {
                    Some(analysis) => analysis,
                    None => seats.insert(SeatAnalysis::analyze(flow, sidecar)?),
                };
                match prior_release_coverage(
                    flow,
                    &fire_points,
                    analysis,
                    exit,
                    point,
                    &sidecar.drops,
                    &candidate,
                )? {
                    PriorCoverage::Uncovered => {}
                    PriorCoverage::SkipCandidate => continue,
                    PriorCoverage::Replace(index) => replace_prior = Some(index),
                }
            }
            if let Some(index) = replace_prior {
                sidecar.drops[index] = candidate;
            } else {
                additions.push(candidate);
            }
        }
    }
    additions.sort_by_key(|drop| {
        (
            drop.target.raw(),
            drop.position
                .anchor_inst()
                .map(|inst| inst.raw())
                .unwrap_or(0),
        )
    });
    sidecar.drops.extend(additions);
    Ok(())
}

fn deduplicate_exit_free_groups(
    sidecar: &mut FunctionSidecar,
    candidates: &[(usize, ValueId, ValueId)],
    drop: &mut HashSet<usize>,
) {
    // Keep the first scheduled release at each (binding, exit) anchor.
    let mut groups: HashMap<(ValueId, ValueId), Vec<usize>> = HashMap::new();
    for &(i, after, binding) in candidates {
        if !drop.contains(&i) {
            groups.entry((binding, after)).or_default().push(i);
        }
    }
    let mut group_keys: Vec<(ValueId, ValueId)> = groups.keys().copied().collect();
    group_keys.sort_by_key(|&(binding, after)| (binding.raw(), after.raw()));
    for key in group_keys {
        let members = groups[&key].clone();
        if members.len() < 2 {
            continue;
        }
        let keep = members[0];
        for &m in &members {
            if m != keep {
                drop.insert(m);
            }
        }
    }
    if drop.is_empty() {
        return;
    }
    let mut kept = Vec::with_capacity(sidecar.drops.len());
    for (i, fp) in sidecar.drops.drain(..).enumerate() {
        if !drop.contains(&i) {
            kept.push(fp);
        }
    }
    sidecar.drops = kept;
}

/// True when `anchor` fires at or after `point` in control flow:
/// a strictly-later program rank, or `anchor` is a loop/branch
/// statement whose body CONTAINS `point` (containers rank before
/// their bodies in the document rank, so the rank test alone
/// under-orders them).
pub(crate) fn anchored_after(
    regions: &FlowRegions,
    order: &[u32],
    anchor: ValueId,
    point: ValueId,
) -> bool {
    order[anchor.index()] > order[point.index()]
        || matches!(
            regions.inst(anchor).tag,
            TirTag::WhileLoop | TirTag::ForRange | TirTag::IfStmt | TirTag::Match
        ) && regions.contains(anchor, point)
}
