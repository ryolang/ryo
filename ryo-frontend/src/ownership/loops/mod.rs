//! Loop ownership analysis — split from `mod.rs`.
//!
//! The walk side (`analyze_loop`) is Flow IR-driven: the header block's
//! steps are the while condition (processed once with the entry state,
//! like the old single `visit_expr(cond)`), and the body fixed point
//! re-walks the body region's blocks per pass with a fresh epoch. The
//! structural `after_flows_off_end` test — "the body's live exit never
//! reaches the backedge" — replaces the old `stmt_must_return` on the
//! last body statement.
//!
//! The post-walk jump-exit Free scheduling (`schedule_loop_exit_frees_in`,
//! `LoopExitCtx`, `schedule_break_continue_frees`) lives in `jumps` —
//! see its module doc.

use super::{
    BranchState, Dominators, FlowRegions, Owner, OwnerState, Ownership, RegionStop, StopKind, Walk,
    binding_state_writes, branch_states_differ, collect_region, flow_owner_place, merge_loop_plain,
    merge_non_monotone, remove_loop_deferred_views,
};
use ryo_core::diag::DiagSink;
use ryo_core::flow::ValueId;
use ryo_core::flow::fire_points::{FirePoint, FirePoints, FireVerdict};
use ryo_core::flow::{BlockId, DropPosition, Flow, Place, Terminator, WriteKind};
use ryo_core::ownership::FunctionSidecar;
use ryo_core::tir::{BindingId, TirTag};
use ryo_core::types::{InternPool, StringId};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

mod jumps;
pub(crate) use jumps::*;

/// The loop-header test block: the block terminating in `WhileTest`/
/// `ForTest` for `loop_inst`. A simple condition tests in the header
/// itself; a match/`and`/`or` condition cuts blocks and lands its test
/// in the condition's join — recorded nowhere, so it is located by a
/// bounded DFS (the condition region is acyclic and ends at the test).
pub(crate) fn loop_test_block(
    flow: &Flow,
    loop_inst: impl Into<ValueId>,
    header: BlockId,
) -> BlockId {
    let loop_inst = loop_inst.into();
    fn is_test(flow: &Flow, loop_inst: ValueId, b: BlockId) -> bool {
        matches!(
            flow.term(b),
            Terminator::WhileTest { loop_inst: li, .. } | Terminator::ForTest { loop_inst: li, .. }
            if *li == loop_inst
        )
    }
    if is_test(flow, loop_inst, header) {
        return header;
    }
    let mut visited = vec![false; flow.blocks.len()];
    let mut stack = vec![header];
    while let Some(b) = stack.pop() {
        if visited[b.0 as usize] {
            continue;
        }
        visited[b.0 as usize] = true;
        if is_test(flow, loop_inst, b) {
            return b;
        }
        stack.extend_from_slice(flow.successors(b));
    }
    unreachable!("every loop has a test block")
}

/// `visit_block`'s `While`/`For` dispatch: header steps once, then the
/// propagate-then-check body fixed point over the body region, then the
/// deferred-projection cleanup. Returns the loop's exit block
/// (continuation — processed later with the merged post-loop state).
pub(crate) fn analyze_loop(
    w: &mut Walk<'_>,
    own: &mut Ownership,
    sink: &mut DiagSink,
    sidecar: &mut FunctionSidecar,
    ph: BlockId,
    epoch: u32,
) -> Result<Option<BlockId>, super::OwnershipError> {
    let (loop_inst, header) = match *w.flow.term(ph) {
        Terminator::While { loop_inst, header } | Terminator::For { loop_inst, header } => {
            (loop_inst, header)
        }
        _ => unreachable!("analyze_loop at a non-loop terminator"),
    };
    let test_block = loop_test_block(w.flow, loop_inst, header);
    let (body, exit) = match *w.flow.term(test_block) {
        Terminator::WhileTest { body, exit, .. } | Terminator::ForTest { body, exit, .. } => {
            (body, exit)
        }
        _ => unreachable!("loop test block holds the test"),
    };
    // Condition region: the header block plus any cascade a match/
    // `and`/`or` condition cuts, ending at the test block (inclusive).
    // For a `while` these steps are the condition — processed ONCE with
    // the entry state (the fixed-point phases walk the body region
    // only, so cond steps never re-run and cond-tied projections are
    // not drained mid-body — the old walk visited the cond exactly
    // once). A `for` test carries no steps; its bounds ran in the
    // pre-header. The test terminator is not dispatched: body and exit
    // are driven explicitly below.
    let (cond_region, _) = collect_region(w.flow, &mut w.region_scratch, header, |b| {
        RegionStop::Through(test_block).kind(b)
    });
    w.walk_block_list(own, sink, sidecar, &cond_region, epoch)?;
    // Body region: blocks reachable from `body` that cannot leave
    // without passing `exit` or the test block (the backedge targets
    // the test, which is not part of the body).
    let (region, _) = collect_region(w.flow, &mut w.region_scratch, body, |b| {
        if b == exit || b == test_block {
            StopKind::Skip
        } else {
            StopKind::Visit
        }
    });
    let mut loop_carried_homes = HashSet::new();
    for &b in &region {
        for step in w.flow.block_steps(b) {
            if w.regions.inst(step.inst).tag != TirTag::Assign {
                continue;
            }
            let view = w.regions.assign_view(step.inst);
            if !view.value.is_param() && w.regions.inst(view.value).tag != TirTag::Match {
                continue;
            }
            let Some(write) = step.facts.write else {
                continue;
            };
            if write.kind != WriteKind::Replace {
                continue;
            }
            let Place::Local { ty, .. } = w.flow.place(write.place) else {
                continue;
            };
            if w.pool.needs_drop(*ty) && own.current_owner.contains_key(&write.place) {
                loop_carried_homes.insert(write.place);
            }
        }
    }
    // A mutable binding assigned from a match in the loop can hold
    // regions produced by any iteration. Give that runtime slot a stable
    // owner identity before the fixed-point walk, so no later release
    // names a producer that may not dominate the loop exit.
    for &home in &loop_carried_homes {
        let dynamic_owner = Owner(home);
        let Some(old_owner) = own.current_owner.insert(home, dynamic_owner) else {
            continue;
        };
        if old_owner != dynamic_owner {
            let state = own
                .states
                .get(&old_owner)
                .cloned()
                .unwrap_or(OwnerState::NotTracked);
            own.states.insert(dynamic_owner, state);
            if !own.current_owner.values().any(|owner| *owner == old_owner) {
                own.states.remove(&old_owner);
            }
        }
    }
    // Record the body region for the post-walk loop-carried scan.
    // The region is marked processed only after the fixed point below:
    // phase passes must re-walk these blocks, and the `processed` mark
    // gates the once-ever walks (the outer driver and enclosing arm
    // lists skip the region from then on).
    w.loop_regions.push((loop_inst, region.clone()));
    w.active_loop_carried_homes.push(loop_carried_homes);
    // Structural whole-region test, never per-owner — the Flow IR
    // replacement for the old `!stmt_must_return(last body stmt)`: the
    // body's end-state reaches the back-edge / post-loop join iff some
    // live region exit falls through (Backedge), breaks to the exit, or
    // continues to the header. A body returning on every live path
    // (only Return exits) cannot complete without exiting the function
    // — its Moved end-state reaches neither the backedge nor the join,
    // so the merges below drop it (merge_non_monotone).
    let after_flows_off_end = region.iter().any(|&b| {
        matches!(
            w.flow.term(b),
            Terminator::Backedge { .. } | Terminator::Break { .. } | Terminator::Continue { .. }
        )
    });

    let snap = own.snapshot_branch();
    let hazard_count = own.owner_hazards.len();
    let default_height_cap = 5 * w.regions.len() + 2;
    let height_cap = match w.loop_height_cap_override.as_mut() {
        Some(super::LoopHeightCapOverride::Uniform(cap)) => *cap,
        #[cfg(test)]
        Some(super::LoopHeightCapOverride::Sequence(caps)) => {
            caps.pop_front().flatten().unwrap_or(default_height_cap)
        }
        None => default_height_cap,
    };
    let converged = propagate_loop(
        w,
        own,
        &region,
        &snap,
        after_flows_off_end,
        loop_inst,
        height_cap,
    )?;
    check_loop(
        w,
        own,
        sink,
        sidecar,
        &region,
        snap,
        after_flows_off_end,
        hazard_count,
        converged,
    )?;
    w.active_loop_carried_homes.pop();
    // P4 (final spec §3.2): projections whose last read is inside this
    // loop (but whose creation is outside it) die at the loop's exit.
    remove_loop_deferred_views(own, loop_inst);
    for &b in region.iter().chain(cond_region.iter()) {
        w.mark_processed(b);
        // Re-stamp the finished region with the enclosing generation's
        // epoch: enclosing once-ever walks (the id-ordered driver, an
        // arm block list) skip it via the epoch guard, while the
        // per-pass phase epochs above stay distinct.
        w.epoch[b.0 as usize] = epoch;
    }
    w.last_inst = Some(loop_inst);
    Ok(Some(exit))
}

struct ConvergedLoop {
    entry: BranchState,
}

// Convergent propagation (G3). Chaotic iteration of a MONOTONE
// loop-entry join to a real fixed point:
//
// Lattice. Per-owner state ordered NotTracked < {Valid, Borrowed} <
// Moved (Moved absorbing; the join never distinguishes Valid vs Borrowed
// once merged — entry first-observed wins — so the two form one class
// below Moved), product-ordered over the owner set; plus live-projection
// and current-generation sets under union (membership grows in one
// direction only); plus first-wins current owners (see `BranchState` — the
// five merge-mutated fields).
//
// Operator monotonicity. Each pass merges `entry ⊔ post-body` with
// `merge_loop_plain`: any-Moved-wins adds Moved-ness and inserts missing
// keys; projections and generations union; current owners keep the entry
// side. The five fields therefore ASCEND the product order (never removes
// a Moved, never shrinks a projection or generation set, never changes a
// seated home).
//
// Convergence test. `differ` compares the PREVIOUS entry against the
// MERGED state now in `own` — the state the iteration actually feeds
// back. Comparing against the RAW post-body state instead is a real bug
// (cap abort): when the body's live exits are Return-only, the merge
// DISCARDS the body's changes (path-local to the exit — see
// merge_loop_plain), the merged entry equals the previous entry (a
// genuine fixed point), while the raw post-body state keeps differing on
// every pass. The merged-vs-entry comparison covers all four
// merge-mutated components (see branch_states_differ) — for
// live_projections by set MEMBERSHIP, not emptiness: the merged set is
// the state the next pass consumes, and `{v1}` vs `{v1, v2}` are
// different states even though both are non-empty — so `differ == false`
// exactly when the next pass could observe nothing new.
//
// Height. Every non-converging pass consumes at least one ascension unit
// on the four monotone maps: a state key inserted or flipped toward Moved
// (≤ 2 per owner), a home or binding-map key inserted (≤ 1 per binding),
// a projection view inserted (≤ 1 per view) — owners, bindings, and views
// are all bounded by the instruction arena A. Projection-set insertion
// was already counted at ≤ 1 unit per view, and the membership witness
// adds no new ascension kind: the join is monotone (pointwise ≥ the
// previous entry), so a membership difference between previous and merged
// entry IS a strict set growth — at least one view inserted — never a
// lateral move that the stricter compare would chase forever. Chain
// height ≤ 2A + A + A + A, so the cap bounds every real pass sequence.
// (For real bodies the walk is state-independent, so the fixed point is
// reached in exactly 2 passes; the bound is the guarantee, not the
// expectation.)
//
// The binding-aware override (`binding_state_writes`) is NOT monotone —
// it can write a binding's end-of-body state over a Moved owner (the
// consume-then-rebind shape), which fed back into the old per-pass merge
// and made the entry oscillate (the old load-bearing two-pass cap existed
// for exactly that). It is therefore kept OUT of the iteration and
// applied once as a final polish on the converged entry — legal because
// no further iteration consumes the result. The check pass and final
// merge see the polished state, matching the old cap's observable
// behavior on the pinned shapes. When the body's live exits are
// Return-only the after side is excluded from the polish (same
// path-locality rule as the merge — a Return-only body's moves/reseats
// never reach the join).
fn propagate_loop(
    w: &mut Walk<'_>,
    own: &mut Ownership,
    region: &[BlockId],
    snap: &BranchState,
    after_flows_off_end: bool,
    loop_inst: ValueId,
    height_cap: usize,
) -> Result<ConvergedLoop, super::OwnershipError> {
    let mut entry_state = snap.clone();
    let mut pass_count = 0usize;
    while pass_count < height_cap {
        pass_count += 1;
        let mut scratch = DiagSink::new();
        // Fresh scratch sidecar: speculative sidecar writes are
        // discarded at the end of each pass, and the walk never reads
        // pre-existing sidecar content (the only readers — LoopExitCtx /
        // the return epilogue — run post-walk against the REAL sidecar).
        let mut staging = FunctionSidecar::new(w.regions.name(), w.regions.len());
        let pass_epoch = w.next_epoch();
        w.walk_phase(own, &mut scratch, &mut staging, region, pass_epoch)?;
        // Move the post-body state out, installing an empty placeholder
        // — the merge overwrites all four fields below.
        let after = own.take_branch(BranchState::default());
        // Compute the binding-aware override writes while `after` is
        // intact; applied only on the converging pass (below) — never
        // fed back into iteration. The pre-owner side is the PRE-LOOP
        // snapshot (not the converged entry): the override models a
        // reseated binding's home holding a fresh value each iteration,
        // so the pre-rebind owner's header state is the one from BEFORE
        // the loop — reproducing the old feedback merge's final state
        // exactly (the pinned consume-then-rebind shape). A Return-only
        // body's after side is path-local to the exit (see the proof
        // comment) and contributes nothing.
        let writes = if after_flows_off_end {
            binding_state_writes(
                &snap.current_owner,
                &[
                    (&snap.current_owner, &snap.states),
                    (&after.current_owner, &after.states),
                ],
            )
        } else {
            Vec::new()
        };
        // Always merge (entry ⊔ post-body) into `own`. The convergence
        // test compares the PREVIOUS entry against THIS MERGED state
        // (not the raw post-body state — see the proof comment): the
        // merged state is what the next pass would walk from.
        let prev_entry = entry_state.clone();
        merge_loop_plain(own, entry_state, after, after_flows_off_end);
        let differ = branch_states_differ(&prev_entry, own);
        if !differ {
            for (owner, state) in writes {
                own.states.insert(owner, state);
            }
            return Ok(ConvergedLoop {
                entry: own.snapshot_branch(),
            });
        }
        entry_state = own.snapshot_branch();
    }
    Err(super::OwnershipError::LoopDidNotConverge {
        function: w.pool.str(w.regions.name()).to_owned(),
        span: w.regions.span(loop_inst),
        passes: pass_count,
    })
}

#[allow(clippy::too_many_arguments)]
fn check_loop(
    w: &mut Walk<'_>,
    own: &mut Ownership,
    sink: &mut DiagSink,
    sidecar: &mut FunctionSidecar,
    region: &[BlockId],
    snap: BranchState,
    after_flows_off_end: bool,
    hazard_count: usize,
    converged: ConvergedLoop,
) -> Result<(), super::OwnershipError> {
    let _ = own.take_branch(converged.entry);
    // Single check pass against the real sink and sidecar: a binding
    // moved inside the body without rebinding before the back-edge
    // surfaces as E0020 on this pass. Speculative hazards are discarded
    // with their staging sidecars; only this pass drives displacement
    // validation.
    own.owner_hazards.truncate(hazard_count);
    let pass_epoch = w.next_epoch();
    w.walk_phase(own, sink, sidecar, region, pass_epoch)?;
    // Final merge with the loop-entry snapshot: the loop may execute
    // zero times, so post-loop state = entry ⊔ post-check-pass.
    let after = own.take_branch(BranchState::default());
    merge_non_monotone(own, snap, after, after_flows_off_end);
    Ok(())
}

/// Per-instruction loop nesting as parent-pointer chains (see the
/// [`LoopNesting`] docs). Built from Flow IR: each loop terminator
/// stamps its header + body region blocks one level deeper than its
/// pre-header context; construction (block id) order visits an outer
/// loop's terminator before any inner loop's, so enclosing loops stamp
/// first and inner loops overwrite with deeper chains. A `for` loop's
/// start/end bounds evaluate in the pre-header block (Flow IR places
/// the *steps* outside the loop) but count as inside the loop — the
/// old TIR-subtree builder counted them too — so they and their
/// operand subtrees are stamped at the loop depth explicitly.
pub(crate) fn collect_loop_nesting(regions: &FlowRegions, flow: &Flow) -> LoopNesting {
    let mut nesting = LoopNesting {
        innermost: vec![None; regions.len()],
        depth: vec![0; regions.len()],
    };
    // Per-block enclosing-loop context, stamped as regions are claimed.
    let mut block_innermost: Vec<Option<ValueId>> = vec![None; flow.blocks.len()];
    let mut block_depth: Vec<u32> = vec![0; flow.blocks.len()];
    let mut scratch = Vec::new();
    let mut mark_scratch = vec![false; regions.len()];
    for b in flow.forward_order() {
        let (loop_inst, header, bounds) = match *flow.term(b) {
            Terminator::While { loop_inst, header } => (loop_inst, header, None),
            Terminator::For { loop_inst, header } => {
                let view = regions.for_range_view(loop_inst);
                (loop_inst, header, Some((view.start, view.end)))
            }
            _ => continue,
        };
        let test_block = loop_test_block(flow, loop_inst, header);
        let (_body, exit) = match *flow.term(test_block) {
            Terminator::WhileTest { body, exit, .. } | Terminator::ForTest { body, exit, .. } => {
                (body, exit)
            }
            _ => unreachable!("loop test block holds the test"),
        };
        let context_innermost = block_innermost[b.0 as usize];
        let context_depth = block_depth[b.0 as usize];
        // The loop instruction itself sits at the enclosing nesting.
        nesting.innermost[loop_inst.index()] = context_innermost;
        nesting.depth[loop_inst.index()] = context_depth;
        let (region, _) = collect_region(flow, &mut scratch, header, |x| {
            if x == exit {
                StopKind::Skip
            } else {
                StopKind::Visit
            }
        });
        let claim = |nesting: &mut LoopNesting, r: ValueId| {
            nesting.innermost[r.index()] = Some(loop_inst);
            nesting.depth[r.index()] = context_depth + 1;
        };
        for &rb in &region {
            for step in flow.block_steps(rb) {
                claim(&mut nesting, step.inst);
            }
            // Structural payloads inside the region (a cond match, a
            // nested loop header, returns) nest at the region depth
            // exactly like the old subtree walk covered them; a nested
            // loop's own claim of its instruction (at its pre-header
            // context) agrees with this value.
            if let Some(p) = flow.term_payload(rb) {
                claim(&mut nesting, p);
            }
            block_innermost[rb.0 as usize] = Some(loop_inst);
            block_depth[rb.0 as usize] = context_depth + 1;
        }
        // For-range bounds: evaluated once in the pre-header but
        // ownership-nested inside the loop (a view read by the bounds
        // re-executes conceptually per the old subtree model).
        if let Some((start, end)) = bounds {
            mark_scratch.fill(false);
            let mut stack = vec![start, end];
            while let Some(r) = stack.pop() {
                if r.is_param() {
                    continue;
                }
                if mark_scratch[r.index()] {
                    continue;
                }
                mark_scratch[r.index()] = true;
                claim(&mut nesting, r);
                regions
                    .walk_child_operands(r, &mut |child| {
                        stack.push(child);
                        Ok(())
                    })
                    .expect("verified Flow operands");
            }
        }
    }
    nesting
}

/// Every in-loop `Assign` value whose binding is declared BEFORE the
/// enclosing loop — loop-carried owners. Driven by the walk-recorded
/// body regions and document-order ranks (replaces the old
/// `collect_assign_writes` + `declared_before_stmt` recursion; the
/// predicate now compares the resolved binding's declaration rank).
pub(crate) fn collect_loop_carried_owners(
    regions: &FlowRegions,
    flow: &Flow,
    w: &Walk<'_>,
) -> HashSet<ValueId> {
    let mut out = HashSet::new();
    for &(loop_inst, ref region) in &w.loop_regions {
        let Some(loop_rank) = w.flow.order_of(loop_inst) else {
            continue;
        };
        for &b in region {
            for step in flow.block_steps(b) {
                if regions.inst(step.inst).tag != TirTag::Assign {
                    continue;
                }
                let view = regions.assign_view(step.inst);
                if w.decl_rank.get(&view.id).is_some_and(|r| *r < loop_rank) {
                    out.insert(view.value);
                    if !view.value.is_param()
                        && regions.inst(view.value).tag == TirTag::Match
                        && let Some(write) = step.facts.write
                        && let Place::Local { decl, .. } = flow.place(write.place)
                    {
                        out.insert(*decl);
                    }
                }
            }
        }
    }
    out
}

/// Per-instruction loop-nesting as parent-pointer chains: each
/// instruction stores only its INNERMOST enclosing `WhileLoop`/
/// `ForRange` and its enclosing-loop count; the full ancestor stack is
/// recovered by walking parent hops. Dense tables indexed by
/// `ValueId::index()`, sized to `regions.len()` (slot 0 stays
/// `None`/0); `None`/depth 0 means "not nested".
#[derive(Clone, Debug, Default)]
pub(crate) struct LoopNesting {
    /// inst → innermost enclosing `WhileLoop`/`ForRange`, `None` at
    /// top level. The parent-hop table.
    innermost: Vec<Option<ValueId>>,
    /// inst → number of enclosing loops.
    depth: Vec<u32>,
}

impl LoopNesting {
    /// Number of loops enclosing `r` (0 at top level).
    pub(crate) fn depth_of(&self, r: impl Into<ValueId>) -> u32 {
        self.depth.get(r.into().index()).copied().unwrap_or(0)
    }

    /// `r`'s enclosing loops, innermost first, by parent hops.
    pub(crate) fn ancestors_innermost_first(
        &self,
        r: impl Into<ValueId>,
    ) -> impl Iterator<Item = ValueId> + '_ {
        let r = r.into();
        let mut cur = self.innermost.get(r.index()).copied().flatten();
        std::iter::from_fn(move || {
            let l = cur?;
            cur = self.innermost[l.index()];
            Some(l)
        })
    }

    /// The enclosing loop whose OWN depth is `d` — innermost-first,
    /// that ancestor is `depth_of(r) - d - 1` parent hops away.
    pub(crate) fn ancestor_at_depth(&self, r: impl Into<ValueId>, d: u32) -> ValueId {
        let r = r.into();
        let depth = self.depth_of(r);
        debug_assert!(
            d < depth,
            "no ancestor at depth {d} (nesting depth {depth})"
        );
        let hops = depth - d - 1;
        let ancestor = self
            .ancestors_innermost_first(r)
            .nth(hops as usize)
            .expect("d < depth_of(r) guarantees the ancestor exists");
        debug_assert_eq!(self.depth_of(ancestor), d);
        ancestor
    }
}

/// Outermost loop whose CFG body region contains `target`.
pub(crate) fn outermost_loop_of(regions: &FlowRegions, target: ValueId) -> Option<ValueId> {
    regions.outermost_loop_of(target)
}

/// True when the resolved binding's declaration precedes `stop` in Flow emission order.
pub(crate) fn declared_before_stmt(
    regions: &FlowRegions,
    binding: BindingId,
    stop: ValueId,
) -> bool {
    regions.declared_before(binding, stop)
}

/// True when the construct's CFG region contains an early return.
pub(crate) fn body_may_return(regions: &FlowRegions, root: ValueId) -> bool {
    regions.may_return(root)
}

/// True when at least one recorded cascade arm reaches the join.
pub(crate) fn if_may_fall_through(regions: &FlowRegions, if_stmt: ValueId) -> bool {
    regions.if_may_fall_through(if_stmt)
}

pub(crate) fn enclosing_if_main_cond(regions: &FlowRegions, target: ValueId) -> Option<ValueId> {
    regions.enclosing_if_main_cond(target)
}

pub(crate) fn branch_may_not_return(regions: &FlowRegions, branch_stmt: ValueId) -> bool {
    !regions.may_return(branch_stmt)
}

pub(crate) fn innermost_branch_of(regions: &FlowRegions, target: ValueId) -> Option<ValueId> {
    regions.innermost_branch_of(target)
}

pub(crate) fn outermost_branch_of(regions: &FlowRegions, target: ValueId) -> Option<ValueId> {
    regions.outermost_branch_of(target)
}

pub(crate) fn declaration_dominates_anchor(
    flow: &Flow,
    fire_points: &FirePoints,
    dominators: &OnceCell<Dominators>,
    declaration: ValueId,
    anchor: ValueId,
) -> bool {
    let Some(declaration_block) = flow
        .step_block_of(declaration)
        .or_else(|| flow.term_block_of(declaration))
    else {
        return false;
    };
    let dominated = |point: FirePoint| {
        dominators
            .get_or_init(|| Dominators::new(flow))
            .dominates(declaration_block, point.block)
    };
    match fire_points.resolve(DropPosition::AfterStep { inst: anchor }) {
        FireVerdict::Resolved(point) => dominated(point),
        FireVerdict::ResolvedPerArm(points) => {
            !points.is_empty() && points.into_iter().all(dominated)
        }
        FireVerdict::NonExact(_) | FireVerdict::Unresolved => false,
    }
}

fn normally_completing_branch(regions: &FlowRegions, branch: ValueId) -> bool {
    regions.normally_completing(branch)
}

/// Last-use Free anchor for a named-binding owner whose raw last read
/// sits inside a branch or loop: the OUTERMOST branch/loop statement's
/// exit (the earliest point dead on ALL paths), except a loop-carried
/// owner read again after the loop anchors at its true last read. A
/// loop-local owner's last read in a normally completing branch anchors
/// at that branch's exit, covering every path through the iteration.
/// Kept for the post-walk passes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn last_use_anchor(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    owner: ValueId,
    after: ValueId,
    sidecar: &FunctionSidecar,
    order: &[u32],
    last_read_by_name: &HashMap<StringId, ValueId>,
    loop_carried_owners: &HashSet<ValueId>,
    fire_points: &FirePoints,
    dominators: &OnceCell<Dominators>,
    return_transferred: bool,
) -> Option<ValueId> {
    // Assignment sites inherit the declaring binding, even when names shadow.
    let binding = owner_binding_decl(regions, owner, pool).and_then(|(site, name)| {
        if regions.inst(site).tag == TirTag::Assign {
            sidecar.assign_binding[site.index()].map(|decl| (decl, name))
        } else {
            Some((site, name))
        }
    });
    let binding_outlives = |branch_stmt: ValueId| {
        binding.is_some_and(|(decl, _)| decl.is_param() || !regions.contains(branch_stmt, decl))
    };
    let outermost = outermost_branch_of(regions, after);
    // A by-move arm takes a payload from the enum. Do not free the enum
    // after its scrutinee read. The arm must read the payload first.
    // Match cleanup frees the payload on consuming arms. It frees the
    // whole enum on other arms. Suppress only a direct scrutinee read
    // of the same binding. Match-free bodies (and anonymous owners)
    // skip the innermost-branch walk entirely: it can only ever yield
    // a `Match` candidate when the body contains one.
    let is_consuming_scrutinee_read = regions.contains_match()
        && binding.is_some()
        && innermost_branch_of(regions, after).is_some_and(|candidate| {
            regions.inst(candidate).tag == TirTag::Match
                && regions.match_view(candidate).scrutinee == after
                && !regions.match_by_move_owner_refs(candidate, pool).is_empty()
                && binding.is_some_and(|(decl, _)| {
                    flow_owner_place(flow, after) == flow_owner_place(flow, decl)
                })
        });
    if is_consuming_scrutinee_read {
        return None;
    }
    // An all-diverging match has no completion point. Do not anchor the
    // scrutinee's last-use Free after it. That position cannot fire.
    // Return and loop-exit cleanup handle each terminating arm.
    if let Some(branch_stmt) = outermost
        && regions.inst(branch_stmt).tag == TirTag::Match
        && flow
            .term_block_of(branch_stmt)
            .is_some_and(|block| matches!(flow.term(block), Terminator::Switch { join: None, .. }))
    {
        return None;
    }
    let branch = outermost
        .filter(|&branch_stmt| binding_outlives(branch_stmt))
        .or_else(|| {
            // A match payload binding lives inside its match arm. If
            // its last read is nested in an if, the match itself cannot
            // anchor the Free because that fires after every arm. Use
            // the nested if join instead. Keep loop and if handling on
            // their existing paths: their exits have separate cleanup
            // rules for values declared inside them.
            outermost.filter(|&branch_stmt| regions.inst(branch_stmt).tag == TirTag::Match)?;
            innermost_branch_of(regions, after).filter(|&branch_stmt| {
                regions.inst(branch_stmt).tag == TirTag::IfStmt && binding_outlives(branch_stmt)
            })
        });
    Some(match branch {
        Some(branch_stmt) => {
            if matches!(
                regions.inst(branch_stmt).tag,
                TirTag::WhileLoop | TirTag::ForRange
            ) && loop_carried_owners.contains(&owner)
                && binding.is_some_and(|(_, name)| {
                    last_read_by_name.get(&name).is_some_and(|read| {
                        read != &after
                            && order.get(read.index()).copied().unwrap_or(0)
                                > order.get(branch_stmt.index()).copied().unwrap_or(0)
                    })
                })
            {
                binding
                    .and_then(|(_, name)| last_read_by_name.get(&name).copied())
                    .unwrap_or(branch_stmt)
            } else {
                branch_stmt
            }
        }
        // The transferred case: the owner has a return-site move
        // hazard (its buffer leaves through a Return on that path), so
        // a free anchored inside the returned-through region would
        // fire AFTER the sret store — freeing the caller's buffer. The
        // binding is declared INSIDE the outermost branch (a loop
        // body): the outermost exit fires once, leaking every earlier
        // iteration; a branch STRICTLY inside the outer construct is
        // reached on the same iteration and a returning arm leaves
        // before it (the return transfer owns that path).
        None if outermost.is_some_and(|branch_stmt| {
            binding.is_some()
                && return_transferred
                && matches!(
                    regions.inst(branch_stmt).tag,
                    TirTag::WhileLoop | TirTag::ForRange
                )
        }) =>
        {
            let declaration = binding.map(|(decl, _)| decl);
            match innermost_branch_of(regions, after) {
                Some(inner)
                    if Some(inner) != outermost
                        && declaration.is_some_and(|decl| {
                            declaration_dominates_anchor(flow, fire_points, dominators, decl, inner)
                        }) =>
                {
                    inner
                }
                _ => after,
            }
        }
        // A loop-local value can use a normally completing branch's exit
        // only when its declaration dominates every firing point.
        None if outermost.is_some_and(|branch_stmt| {
            binding.is_some()
                && matches!(
                    regions.inst(branch_stmt).tag,
                    TirTag::WhileLoop | TirTag::ForRange
                )
        }) =>
        {
            let declaration = binding.map(|(decl, _)| decl);
            let ancestors = ancestor_branches_of(regions, after);
            let loop_depth = ancestors.iter().rposition(|&branch_stmt| {
                matches!(
                    regions.inst(branch_stmt).tag,
                    TirTag::WhileLoop | TirTag::ForRange
                ) && declaration.is_some_and(|decl| regions.contains(branch_stmt, decl))
            });
            loop_depth
                .and_then(|depth| {
                    ancestors
                        .iter()
                        .skip(depth + 1)
                        .copied()
                        .find(|&candidate| {
                            let arm_local_tokens = declaration.is_some_and(|decl| {
                                decl == candidate && !flow.token_places(decl).is_empty()
                            });
                            !arm_local_tokens
                                && normally_completing_branch(regions, candidate)
                                && declaration.is_some_and(|decl| {
                                    declaration_dominates_anchor(
                                        flow,
                                        fire_points,
                                        dominators,
                                        decl,
                                        candidate,
                                    )
                                })
                        })
                })
                .unwrap_or(after)
        }
        _ => after,
    })
}

/// All branch constructs containing `target`, outermost first.
pub(crate) fn ancestor_branches_of(regions: &FlowRegions, target: ValueId) -> Vec<ValueId> {
    regions.ancestors(target)
}

/// The binding whose initializer or replacement value produced `owner`.
pub(crate) fn owner_binding_decl(
    regions: &FlowRegions,
    owner: ValueId,
    _pool: &InternPool,
) -> Option<(ValueId, StringId)> {
    for block in regions.flow().forward_order() {
        for step in regions.flow().block_steps(block) {
            match regions.inst(step.inst).tag {
                TirTag::VarDecl => {
                    let view = regions.var_decl_view(step.inst);
                    if view.initializer == owner || step.inst == owner {
                        return Some((step.inst, regions.binding_name(view.id)));
                    }
                }
                TirTag::Assign => {
                    let view = regions.assign_view(step.inst);
                    if view.value == owner {
                        return Some((step.inst, regions.binding_name(view.id)));
                    }
                }
                _ => {}
            }
        }
    }
    for (owner_inst, places) in regions.flow().token_places_iter() {
        if !matches!(
            regions.inst(owner_inst).tag,
            TirTag::Match | TirTag::Destructure
        ) {
            continue;
        }
        for &place in places {
            let ryo_core::flow::Place::Token { inst, name, .. } = regions.flow().place(place)
            else {
                continue;
            };
            if *inst == owner {
                return Some((owner_inst, *name));
            }
        }
    }
    None
}

/// Insert into an arg-partition set. These sets are arg-count-sized
/// (usually ≤ 3 entries, very often empty), so a linear-scan Vec beats
/// a HashSet.
pub(crate) fn push_unique(set: &mut Vec<Owner>, owner: Owner) {
    if !set.contains(&owner) {
        set.push(owner);
    }
}
