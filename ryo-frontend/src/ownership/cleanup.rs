//! Cleanup scheduling and destruction anchors.

use super::FlowRegions;
use super::exit_frees::every_path_passes_through;
use super::{
    DeadStoreAnalysis, Dominators, HazardKind, Owner, OwnerState, Ownership, PromoCandidate,
    UNTRACKED_PLACE, anchored_after, body_may_return, branch_may_not_return,
    canonicalize_current_home_releases, convert_honored_reseat_drops, declaration_dominates_anchor,
    declared_before_stmt, enclosing_if_main_cond, if_may_fall_through, inout_escape_owner,
    last_use_anchor, outermost_branch_of, outermost_loop_of, owner_sort_key,
    schedule_loop_exit_frees_in, schedule_return_epilogue_frees, schedule_unchanged_reseat_frees,
    suppress_redundant_exit_frees,
};
use ryo_core::diag::{Diag, DiagCode, DiagSink};
use ryo_core::flow::ValueId;
use ryo_core::flow::fire_points::FirePoints;
use ryo_core::flow::{BlockId, DropOp, DropPosition, Flow, Terminator};
use ryo_core::ownership::{FunctionSidecar, PromoFree};
use ryo_core::tir::{TirData, TirTag};
use ryo_core::types::{InternPool, StringId, TypeKind};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

pub(crate) struct CleanupContext<'a> {
    pub(super) regions: &'a FlowRegions<'a>,
    pub(super) flow: &'a Flow,
    pub(super) pool: &'a InternPool,
    pub(super) fire_points: FirePoints<'a>,
    pub(super) dominators: OnceCell<Dominators>,
    pub(super) order: &'a [u32],
    pub(super) projections_of: &'a HashMap<Owner, Vec<ValueId>>,
    pub(super) last_use: &'a HashMap<ValueId, ValueId>,
    pub(super) last_read_by_name: &'a HashMap<StringId, ValueId>,
    pub(super) loop_carried_owners: &'a HashSet<ValueId>,
    pub(super) reassign_targets: &'a HashSet<Owner>,
    pub(super) live_binding_owners: &'a HashSet<Owner>,
    pub(super) inout_escape_owners: &'a HashSet<Owner>,
    pub(super) reassign_orders: &'a HashMap<ValueId, Vec<ValueId>>,
    pub(super) displacement_orders: &'a HashMap<ValueId, Vec<ValueId>>,
    pub(super) decl_of_init: &'a HashMap<ValueId, ValueId>,
    pub(super) assign_value_of: &'a HashMap<ValueId, ValueId>,
    pub(super) dead_stores: &'a DeadStoreAnalysis,
}

fn instruction_last_use_drop(
    ctx: &CleanupContext<'_>,
    own: &Ownership,
    sidecar: &FunctionSidecar,
    owner: Owner,
    r: ValueId,
) -> Option<DropOp> {
    let stale_reassign_target =
        ctx.reassign_targets.contains(&owner) && !ctx.live_binding_owners.contains(&owner);
    if stale_reassign_target || ctx.inout_escape_owners.contains(&owner) {
        return None;
    }
    let &after = ctx.last_use.get(&r)?;
    // Arm prologues deep-copy shared catch payloads after the scrutinee
    // step, so the original error cannot be released at that earlier read.
    let after = ctx
        .regions
        .direct_catch_matches()
        .find(|&match_inst| {
            let scrutinee = ctx.regions.match_view(match_inst).scrutinee;
            scrutinee == after && own.underlying_owner(scrutinee) == owner
        })
        .unwrap_or(after);
    if own.saved_read_moved_on_merged_paths(ctx.flow, after) {
        return None;
    }
    let after = if own.generations_at_read(after).is_some() {
        ctx.flow
            .uses_of(after)
            .iter()
            .max_by_key(|usage| ctx.flow.order_of(usage.user).unwrap_or(0))
            .map(|usage| usage.user)
            .unwrap_or(after)
    } else {
        after
    };
    // P5 (final spec §3.2): defer the destruction to
    // the last use of any projection of this owner.
    let after = defer_anchor(
        after,
        &owner,
        ctx.projections_of,
        ctx.last_use,
        &own.view_last_use,
        ctx.order,
    );
    // Conditional last use: a named binding whose LAST
    // READ is inside a branch/loop is re-anchored by
    // `last_use_anchor` (see loops.rs) — normally to
    // the branch exit, the earliest point where the
    // value is dead on ALL paths, EXCEPT a loop-carried
    // owner whose binding is read again after the loop.
    let anchor = last_use_anchor(
        ctx.regions,
        ctx.flow,
        ctx.pool,
        r,
        after,
        sidecar,
        ctx.order,
        ctx.last_read_by_name,
        ctx.loop_carried_owners,
        &ctx.fire_points,
        &ctx.dominators,
        own.owner_hazards.iter().any(|&(o, site, kind)| {
            o == owner
                && matches!(kind, HazardKind::Move)
                && matches!(
                    ctx.regions.inst(site).tag,
                    TirTag::Return | TirTag::ReturnVoid
                )
        }),
    )?;
    if covered_by_later_reassign(ctx, owner, r, anchor) {
        return None;
    }
    Some(DropOp {
        position: DropPosition::AfterStep { inst: anchor },
        target: r,
        binding: None,
        span: ctx.regions.span(r),
    })
}

fn covered_by_later_reassign(
    ctx: &CleanupContext<'_>,
    owner: Owner,
    r: ValueId,
    anchor: ValueId,
) -> bool {
    // Anchor-order suppression: the owner is its
    // binding's current owner (the stale-target check
    // above did not fire — a loop merge's first-wins
    // reseat leaves the PRE-reassign owner seated), but
    // the binding is reassigned AFTER this anchor. The
    // reassign-Free then releases this exact buffer at
    // the first store that displaces it, and a later
    // current-home release frees the slot's content —
    // so scheduling a last-use Free here double-frees.
    // Whatever the binding holds after its last
    // reassign is released by that value's own final
    // Free (last-use / dead-store / loop-exit), which
    // uses the same home slot. The reassign set
    // is the owner's OWN binding (its declaring
    // VarDecl): a same-named shadow's reassigns target
    // a different binding and home slot, so they must
    // not suppress this owner — when they did, the
    // outer buffer leaked on every path where the
    // outer reassign never ran.
    // A value belongs to exactly one binding's
    // home-slot lineage — either a declaring VarDecl's
    // init or a single reseating Assign's value, never
    // both — so the `.or()` below is unambiguous.
    debug_assert!(
        !(ctx.decl_of_init.contains_key(&r) && ctx.assign_value_of.contains_key(&r)),
        "owner {r:?} is both a VarDecl init and an Assign value"
    );
    if ctx.reassign_targets.contains(&owner)
        && let Some(&binding) = ctx.decl_of_init.get(&r).or(ctx.assign_value_of.get(&r))
        && ctx.displacement_orders.get(&binding).is_some_and(|v| {
            v.iter()
                .any(|&rr| anchored_after(ctx.regions, ctx.order, rr, anchor))
        })
    {
        return true;
    }
    false
}

fn param_last_use_drop(ctx: &CleanupContext<'_>, own: &Ownership, owner: Owner) -> Option<DropOp> {
    // A param owner: an `inout str` param's value escapes
    // through the write-back pointer — never freed by the
    // callee, even if a branch merge left its owner stamped
    // Valid.
    let ryo_core::flow::Place::Param { index, .. } = ctx.flow.place(owner.0) else {
        return None;
    };
    let idx = *index as usize;
    if ctx.regions.params()[idx].mode == ryo_core::tir::ParamMode::Inout {
        return None;
    }
    // Anchor the Free after the param's last read — the
    // same policy locals get — so later statements that
    // never touch the param don't keep its buffer alive.
    // A never-read param keeps the old anchor (after the
    // last body statement): it must still be freed exactly
    // once.
    let after = match ctx.last_use.get(&ValueId::param(idx)) {
        Some(&after) => {
            // P5 (final spec §3.2): defer the destruction to
            // the last use of any projection of this param
            // (a slice of it keeps the buffer alive).
            let after = defer_anchor(
                after,
                &owner,
                ctx.projections_of,
                ctx.last_use,
                &own.view_last_use,
                ctx.order,
            );
            // Conditional last use: same re-anchor as `Inst`
            // owners — a last read inside a branch frees at
            // the branch's exit. Anchoring after the read
            // itself fires per-iteration in loops (UAF on
            // later reads) and never fires on not-taken
            // arms (leak); arms that `return` are covered
            // by the return epilogue. The declared-before
            // check locals need is trivially true here:
            // params precede the body.
            Some(outermost_branch_of(ctx.regions, after).unwrap_or(after))
        }
        None => ctx.regions.last_body_value(),
    }?;
    Some(DropOp {
        position: DropPosition::AfterStep { inst: after },
        target: ValueId::param(idx),
        binding: None,
        span: ctx.regions.params()[idx].span,
    })
}

pub(crate) fn schedule_last_use_frees(
    ctx: &CleanupContext<'_>,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
) {
    // Iterate owners in a sorted order so `drops` push
    // order does not depend on HashMap iteration order.
    let mut sorted_states: Vec<(Owner, OwnerState)> =
        own.states.iter().map(|(o, s)| (*o, s.clone())).collect();
    sorted_states.sort_by_key(|(o, _)| owner_sort_key(o));
    for (owner, state) in &sorted_states {
        if !matches!(state, OwnerState::Valid) {
            continue;
        }
        let drop = match owner.inst_value(ctx.flow) {
            Some(r) => instruction_last_use_drop(ctx, own, sidecar, *owner, r),
            None => param_last_use_drop(ctx, own, *owner),
        };
        if let Some(mut drop) = drop {
            if own.current_owner.get(&owner.0) == Some(owner)
                && own
                    .current_generations
                    .get(&owner.0)
                    .is_some_and(|generations| generations.len() > 1)
            {
                drop.binding = Some(owner.0);
            }
            sidecar.drops.push(drop);
        }
    }
    // Joined alternatives share the owner pass's single current-home release.
    let mut current_home_writes: Vec<_> = own
        .current_generations
        .iter()
        .filter_map(|(home, writes)| {
            if writes.len() == 1 {
                writes.first().map(|write| (*home, *write))
            } else {
                None
            }
        })
        .filter(|(home, write)| {
            let owner = Owner(*home);
            own.replaced_read_homes.contains(home)
                && own.current_owner.get(home) == Some(&owner)
                && matches!(own.states.get(&owner), Some(OwnerState::Valid))
                && *write != owner.value(ctx.flow)
        })
        .collect();
    current_home_writes.sort_by_key(|(home, write)| (home.0, write.raw()));
    for (home, write) in current_home_writes {
        if let Some(drop) = instruction_last_use_drop(ctx, own, sidecar, Owner(home), write) {
            sidecar.drops.push(drop);
        }
    }
}

pub(crate) fn schedule_anonymous_temp_frees(
    ctx: &CleanupContext<'_>,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
) {
    // Anonymous-temporary frees: temp_owners still Valid at function
    // exit need their own Free anchored after their latest consumer —
    // UNLESS the temp was ever a named binding's initializer/value, in
    // which case its Free is owned by the last-use / dead-store /
    // free_on_reassign / loop-exit pass and must be skipped here to
    // avoid a double-free.
    //
    // This "was a named init" predicate is a TIR-shape fact, not a
    // lattice-state fact, so it is derived statically via
    // `collect_named_inits`. The old implementation carried a
    // walk; the static set is merge-immune where a
    // `current_owner.values()` derivation would not be (it drops a
    // loop-rebound temp at the loop merge but the temp is still freed
    // by the loop-exit pass, so the dynamic classifier would schedule
    // a spurious second Free). The static set is provably equivalent
    // to the old sticky set across all cases.
    let named_inits: HashSet<ValueId> = collect_named_inits(ctx.regions, ctx.flow);
    let consumer_of = find_consumers(ctx.flow);
    let mut sorted_temps: Vec<Owner> = own.temp_owners.iter().copied().collect();
    sorted_temps.sort_by_key(owner_sort_key);
    for temp in sorted_temps {
        // Temps always name an instruction, never a param.
        let Some(t) = temp.inst_value(ctx.flow) else {
            continue;
        };
        if named_inits.contains(&t) {
            // Freed by the last-use / dead-store / free_on_reassign /
            // loop-exit pass — skip to avoid a double-free.
            continue;
        }
        if !matches!(own.states.get(&temp), Some(OwnerState::Valid)) {
            // Already moved (flowed into a `move` arg, return, etc.).
            continue;
        }
        let consumer = consumer_of
            .get(&t)
            .and_then(|consumers| {
                consumers
                    .iter()
                    .copied()
                    .max_by_key(|consumer| ctx.order.get(consumer.index()).copied().unwrap_or(0))
            })
            .or_else(|| {
                ctx.flow
                    .statement_root(t)
                    .filter(|&root| root != t || matches!(ctx.regions.inst(t).tag, TirTag::Call))
            });
        if let Some(consumer) = consumer {
            // P5 (final spec §3.2): a sliced temp stays alive until
            // the projection's last use (e.g. `v = (a + b)[0:1]` keeps
            // the concat buffer alive through reads of `v`).
            let anchor = defer_anchor(
                consumer,
                &temp,
                ctx.projections_of,
                ctx.last_use,
                &own.view_last_use,
                ctx.order,
            );
            // A temp PRODUCED in an if's main condition exists on every
            // path through the branch (the condition is always
            // evaluated), so anchor its Free after the if itself: codegen
            // then emits it in the merge block on all paths. Anchoring
            // after the consumer lets the end-of-statement sweep fire
            // inside the taken arm only, leaking the temp on every
            // not-taken path. Skip when no path reaches the merge block
            // (every arm returns or jumps out) — the anchor would never
            // fire there; the return-epilogue / loop-exit passes own
            // those paths.
            let anchor = match enclosing_if_main_cond(ctx.regions, t) {
                Some(if_stmt) if if_may_fall_through(ctx.regions, if_stmt) => if_stmt,
                _ => anchor,
            };
            // A P5-deferred anchor can land inside a conditional arm (a
            // view of the temp used only there). When the producer
            // dominates the conditional, re-anchor at its completion:
            // fallthrough paths release at the join and diverging paths
            // use return-epilogue cleanup. An arm anchor would leak on
            // the other paths (path coverage proves it). A producer
            // created inside the conditional keeps the arm anchor: its
            // slot is uninitialized on the other paths, so a
            // completion-anchored Free would release garbage.
            let anchor = ctx
                .regions
                .ancestors(anchor)
                .into_iter()
                .find(|&branch_stmt| {
                    matches!(
                        ctx.regions.inst(branch_stmt).tag,
                        TirTag::IfStmt | TirTag::Match
                    ) && declaration_dominates_anchor(
                        ctx.flow,
                        &ctx.fire_points,
                        &ctx.dominators,
                        t,
                        branch_stmt,
                    )
                })
                .unwrap_or(anchor);
            sidecar.drops.push(DropOp {
                position: DropPosition::AfterStep { inst: anchor },
                target: t,
                binding: None,
                span: ctx.regions.span(t),
            });
        }
        // No consumer or enclosing statement = unreachable from any
        // body statement. Don't emit (codegen's inst_values won't have
        // ptr/cap either).
    }
}

fn promotion_anchor(ctx: &CleanupContext<'_>, own: &Ownership, cand: PromoCandidate) -> ValueId {
    let rank = |r: ValueId| ctx.order.get(r.index()).copied().unwrap_or(0);
    let bound = own.root_owner.contains_key(&Owner(
        own.inst_place[cand.view_inst.index()].expect("view owner place"),
    ));
    if !bound {
        // Transient slice (e.g. `print(s[0:1])`): the projection
        // dies with its enclosing statement.
        return cand.stmt;
    }
    if let Some(loop_ref) = Ownership::dense_get(&own.view_defer_loop, cand.view_inst) {
        // Created outside a loop, last read inside it: dies at
        // the loop's exit. The creation dominates the loop, so
        // the scratch slot is initialized on every path here.
        loop_ref
    } else if let Some(lu) = Ownership::dense_get(&own.view_last_use, cand.view_inst) {
        // P5: a reslice of this view (e.g. `w = s[0:2];
        // v = w[0:1]`) keeps the same promotion buffer alive —
        // defer to the last use of any projection of this view,
        // exactly as owner frees do.
        let lu = defer_anchor(
            lu,
            &Owner(own.inst_place[cand.view_inst.index()].expect("view owner place")),
            ctx.projections_of,
            ctx.last_use,
            &own.view_last_use,
            ctx.order,
        );
        // Conditional last use: re-anchor to the branch exit —
        // but only when the view's creation dominates the
        // branch, else the slot may be uninitialized on the
        // skipped path (mirrors the declared-before check of
        // the Owner::Param free path).
        match outermost_branch_of(ctx.regions, lu) {
            Some(branch_stmt)
                if branch_may_not_return(ctx.regions, branch_stmt)
                    && rank(cand.view_inst) < rank(branch_stmt) =>
            {
                branch_stmt
            }
            _ => lu,
        }
    } else {
        // No possible binding read reaches this view, so its
        // promotion buffer can be freed at creation. Loop
        // back-edges and zero-iteration exits are included in
        // the view-liveness fixed point.
        cand.stmt
    }
}

fn schedule_promotion_exit_frees(
    ctx: &CleanupContext<'_>,
    sidecar: &mut FunctionSidecar,
    exit_stmt: ValueId,
    promo_anchors: &[(ValueId, ValueId)],
    emitted: &mut HashSet<(ValueId, ValueId)>,
) {
    // Each candidate's normal free has one anchor, so returns and the
    // synthesized fallthrough return need backstop frees on paths that
    // bypass it. Flag-conditional emission makes duplicate path coverage
    // harmless. Skip a normal anchor on this statement and dedupe repeated
    // exits through the shared set, preserving candidate order.
    for &(base, normal_anchor) in promo_anchors {
        if normal_anchor == exit_stmt {
            continue;
        }
        if !emitted.insert((exit_stmt, base)) {
            continue;
        }
        sidecar.promotion_frees.push(PromoFree {
            position: DropPosition::AfterStep { inst: exit_stmt },
            base,
            span: ctx.regions.span(exit_stmt),
        });
    }
}

pub(crate) fn schedule_promotion_frees(
    ctx: &CleanupContext<'_>,
    own: &mut Ownership,
    sidecar: &mut FunctionSidecar,
    block_order: &[BlockId],
) {
    let candidates = std::mem::take(&mut own.promo_candidates);
    // (base, normal anchor) pairs, kept for the exit epilogues below.
    let mut promo_anchors: Vec<(ValueId, ValueId)> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let after = promotion_anchor(ctx, own, cand);
        sidecar.promotion_frees.push(PromoFree {
            position: DropPosition::AfterStep { inst: after },
            base: cand.base,
            span: ctx.regions.span(cand.view_inst),
        });
        // Pair the allocation identity with the base's releases.
        sidecar.promo_allocs.push(PromoFree {
            position: DropPosition::AfterStep {
                inst: cand.view_inst,
            },
            base: cand.base,
            span: ctx.regions.span(cand.view_inst),
        });
        promo_anchors.push((cand.base, after));
    }

    let mut return_stmts: Vec<ValueId> = Vec::new();
    collect_return_stmts(ctx.flow, block_order, &mut return_stmts);
    let mut promo_epilogue_emitted: HashSet<(ValueId, ValueId)> = HashSet::new();
    for return_stmt in return_stmts {
        schedule_promotion_exit_frees(
            ctx,
            sidecar,
            return_stmt,
            &promo_anchors,
            &mut promo_epilogue_emitted,
        );
    }

    if let Some(last) = ctx.regions.last_body_value() {
        let may_fall_through = match ctx.regions.inst(last).tag {
            TirTag::Return | TirTag::ReturnVoid => false,
            TirTag::IfStmt => if_may_fall_through(ctx.regions, last),
            _ => true,
        };
        if may_fall_through {
            schedule_promotion_exit_frees(
                ctx,
                sidecar,
                last,
                &promo_anchors,
                &mut promo_epilogue_emitted,
            );
        }
    }
}

pub(crate) fn drain_dead_stores(
    ctx: &CleanupContext<'_>,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
    warnings: &mut DiagSink,
) {
    // Warnings (W0001 below, W0003/W0004 in frees.rs) go to the
    // `warnings` buffer, never `sink`: `check` flushes the buffer only
    // when the whole unit is error-free, so an error from any function
    // — analyzed before or after this one — silences them all.

    // Release owned regions left at exit. A read on a later iteration
    // suppresses W0001 and leaves exit cleanup in place. Skip owners
    // already covered by `free_on_reassign`.
    let mut sorted_dead: Vec<(Owner, super::DeadStoreEntry)> = ctx
        .dead_stores
        .pending()
        .map(|(o, v)| (*o, *v))
        // The shared untracked sentinel (error-shaped TIR seats) owns
        // nothing schedulable; the unit's own diagnostic carries it.
        .filter(|(o, _)| o.0 != UNTRACKED_PLACE)
        .collect();

    sorted_dead.sort_by_key(|(o, _)| owner_sort_key(o));
    for (owner, (_, span, decl_inst, home)) in &sorted_dead {
        // Bound to an `inout str` param: the value escapes through the
        // write-back — it IS used, just not by any TIR instruction the
        // pass can see. Checked by parameter home and mode (not by current
        // owner): a rebind inside a branch is discarded by the merge, leaving
        // the entry keyed by a branch-local owner the exit-time escape set
        // can't see. Same-named shadow bindings still warn. No W0001, no Free.
        if matches!(
            ctx.flow.place(*home),
            ryo_core::flow::Place::Param { index, .. }
                if ctx.regions.params()[*index as usize].mode == ryo_core::tir::ParamMode::Inout
        ) {
            continue;
        }
        if ctx.inout_escape_owners.contains(owner) {
            continue;
        }
        // Never pile a warning onto an already-failing unit — `check`
        // drops this buffer if any error fired anywhere in the unit.
        if let Some((warning_name, warning_span, _, _)) = ctx.dead_stores.unread_for_pending(owner)
        {
            warnings.emit(Diag::warning(
                warning_span,
                DiagCode::DeadStore,
                format!(
                    "value `{}` is declared but never used",
                    ctx.pool.str(warning_name)
                ),
            ));
        }
        if decl_inst.is_param()
            || !matches!(
                own.states.get(owner),
                Some(OwnerState::Valid | OwnerState::Moved { .. })
            )
        {
            continue;
        }
        let saved_initializer =
            if !decl_inst.is_param() && ctx.regions.inst(*decl_inst).tag == TirTag::VarDecl {
                let initializer = ctx.regions.var_decl_view(*decl_inst).initializer;
                (!initializer.is_param()
                    && *home != owner.0
                    && own.generations_at_read(initializer).is_some())
                .then_some(initializer)
            } else {
                None
            };
        if ctx.reassign_targets.contains(owner) && saved_initializer.is_none() {
            // The reassignment Free already covers this owner;
            // emitting another dead-store Free would double-free.
            continue;
        }
        if own.owner_hazards.iter().any(|(candidate, site, kind)| {
            *candidate == *owner
                && *kind == HazardKind::Move
                && ctx
                    .flow
                    .step_block_of(*site)
                    .or_else(|| ctx.flow.term_block_of(*site))
                    .is_some_and(|block| !ctx.flow.blocks[block.0 as usize].unreachable)
                && ctx.order[site.index()] > ctx.order[decl_inst.index()]
        }) {
            continue;
        }
        // A dead reassign INSIDE A LOOP for a binding declared
        // before that loop: anchor the Free after the outermost loop
        // rather than after the in-loop assign. The in-loop anchor
        // fires only when the body executes — the zero-iteration path
        // leaks the pre-loop buffer. The after-loop anchor emits the
        // binding's CURRENT FatLocals (the init→name map): the final iteration's
        // value on taken paths, the pre-loop value on zero iterations.
        // A non-revisit store needs an in-loop Free when the body may
        // return. A revisit store instead uses the return epilogue so a
        // later iteration can still read it before the loop-exit Free.
        let (anchor, also_in_body) = match outermost_loop_of(ctx.regions, *decl_inst) {
            Some(loop_stmt)
                if ctx.flow.place(*home).binding_id().is_some_and(|binding| {
                    declared_before_stmt(ctx.regions, binding, loop_stmt)
                }) =>
            {
                let may_return = body_may_return(ctx.regions, loop_stmt);
                (
                    loop_stmt,
                    may_return && !ctx.dead_stores.reads_on_revisit(owner),
                )
            }
            _ => (*decl_inst, false),
        };
        sidecar.drops.push(DropOp {
            position: DropPosition::AfterStep { inst: anchor },
            target: saved_initializer.unwrap_or_else(|| owner.value(ctx.flow)),
            binding: saved_initializer.is_some().then_some(*home),
            span: *span,
        });
        if also_in_body {
            sidecar.drops.push(DropOp {
                position: DropPosition::AfterStep { inst: *decl_inst },
                target: saved_initializer.unwrap_or_else(|| owner.value(ctx.flow)),
                binding: saved_initializer.is_some().then_some(*home),
                span: *span,
            });
        }
    }

    // Match-arm bindings never read inside their arm (M12): ownership
    // already scheduled their arm-gated Frees; only W0001 belongs here.
    for (name, span, _, home) in ctx.dead_stores.arm_dead_stores() {
        let hidden_union_binding = ctx.flow.token_places_iter().any(|(owner, places)| {
            if !places.contains(&home) || ctx.regions.inst(owner).tag != TirTag::Match {
                return false;
            }
            let scrutinee = ctx.regions.match_view(owner).scrutinee;
            matches!(
                ctx.pool.kind(ctx.regions.inst(scrutinee).ty),
                TypeKind::ErrorUnion | TypeKind::InferredErrorUnion
            )
        });
        // Sema owns unused-binding warnings for hidden catch bindings.
        if hidden_union_binding {
            continue;
        }
        warnings.emit(Diag::warning(
            span,
            DiagCode::DeadStore,
            format!("value `{}` is declared but never used", ctx.pool.str(name)),
        ));
    }
}

/// Resolve RHS move hazards into join obligations. `SeatAnalysis` splits each
/// block-start obligation into retained-edge releases and transferred-edge no-ops.
fn schedule_short_circuit_frees(
    ctx: &CleanupContext<'_>,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
) {
    let short_circuits: Vec<_> = ctx
        .flow
        .forward_order()
        .flat_map(|block| ctx.flow.block_steps(block).iter())
        .filter_map(|step| {
            let inst = ctx.regions.inst(step.inst);
            if !matches!(inst.tag, TirTag::BoolAnd | TirTag::BoolOr) {
                return None;
            }
            let TirData::BinOp { rhs, .. } = inst.data else {
                return None;
            };
            ctx.flow
                .step_block_of(step.inst)
                .map(|join| (step.inst, rhs, join))
        })
        .collect();
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for &(owner, site, kind) in &own.owner_hazards {
        if kind != HazardKind::Move
            || !matches!(own.states.get(&owner), Some(OwnerState::Moved { .. }))
        {
            continue;
        }
        if ctx
            .flow
            .step_block_of(site)
            .or_else(|| ctx.flow.term_block_of(site))
            .is_none_or(|block| ctx.flow.blocks[block.0 as usize].unreachable)
        {
            continue;
        }
        let value = owner.value(ctx.flow);
        let home = match ctx.flow.place(owner.0) {
            ryo_core::flow::Place::Local { .. } | ryo_core::flow::Place::Param { .. } => {
                Some(owner.0)
            }
            _ => {
                let binding = ctx
                    .flow
                    .local_of_decl(value)
                    .map(|_| value)
                    .or_else(|| ctx.decl_of_init.get(&value).copied())
                    .or_else(|| ctx.assign_value_of.get(&value).copied());
                binding.and_then(|binding| {
                    ctx.flow.local_of_decl(binding).or_else(|| {
                        binding
                            .as_param_index()
                            .map(|index| own.param_places[index as usize])
                    })
                })
            }
        };
        let Some(home) = home else { continue };
        for &(bool_inst, rhs, join) in &short_circuits {
            if site != rhs && !ctx.regions.contains(rhs, site) {
                continue;
            }
            let transferred_later =
                own.owner_hazards
                    .iter()
                    .any(|&(other, other_site, other_kind)| {
                        other == owner
                            && other_kind == HazardKind::Move
                            && other_site != site
                            && ctx.order[other_site.index()] > ctx.order[bool_inst.index()]
                            && ctx
                                .flow
                                .step_block_of(other_site)
                                .or_else(|| ctx.flow.term_block_of(other_site))
                                .is_some_and(|block| {
                                    every_path_passes_through(ctx.flow, join, block)
                                })
                    });
            if transferred_later || !seen.insert((owner, join)) {
                continue;
            }
            candidates.push(DropOp {
                position: DropPosition::BlockStart { block: join },
                target: value,
                binding: Some(home),
                span: owner.span(ctx.flow, ctx.regions),
            });
        }
    }
    for candidate in &candidates {
        let DropPosition::BlockStart { block: join } = candidate.position else {
            unreachable!("short-circuit candidates start at the join")
        };
        sidecar.drops.retain(|drop| {
            if drop.target != candidate.target {
                return true;
            }
            match drop.position {
                DropPosition::BlockStart { block } if block == join => false,
                DropPosition::AfterEdge { to, .. } if to == join => false,
                DropPosition::AfterStep { inst }
                    if ctx
                        .flow
                        .step_block_of(inst)
                        .or_else(|| ctx.flow.term_block_of(inst))
                        == Some(join) =>
                {
                    false
                }
                _ => true,
            }
        });
    }
    sidecar.drops.extend(candidates);
}

pub(crate) fn finalize_cleanup(
    ctx: &CleanupContext<'_>,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
    optional_optimizations: bool,
    _sink: &mut DiagSink,
) -> Result<(), String> {
    sidecar.transfers = own
        .owner_hazards
        .iter()
        .filter_map(|&(owner, site, kind)| {
            (kind == HazardKind::Move).then_some(ryo_core::ownership::StorageTransfer {
                source: owner.0,
                target: owner.value(ctx.flow),
                site,
            })
        })
        .collect();
    sidecar
        .transfers
        .sort_by_key(|transfer| (transfer.site.raw(), transfer.source.0));
    sidecar.transfers.dedup();

    // Release the original owner on arm exits that still hold it.
    convert_honored_reseat_drops(
        ctx.regions,
        own,
        ctx.dead_stores,
        ctx.flow,
        sidecar,
        ctx.decl_of_init,
        ctx.assign_value_of,
    );

    // Drop redundant branch-exit Frees of branch-reseated regions before
    // the loop-exit / return-epilogue passes dedup against the schedule.
    suppress_redundant_exit_frees(
        ctx.regions,
        ctx.flow,
        own,
        sidecar,
        ctx.order,
        ctx.decl_of_init,
        ctx.assign_value_of,
        ctx.displacement_orders,
    );

    // Loop-exit Frees run LAST so they can inspect the now-complete
    // `drops` schedule and only add jump-anchored Frees for inside-loop
    // owners that no earlier pass already covered.
    schedule_loop_exit_frees_in(
        ctx.regions,
        ctx.flow,
        ctx.pool,
        own,
        sidecar,
        &ctx.dominators,
    );

    schedule_return_epilogue_frees(
        ctx.regions,
        ctx.flow,
        own,
        ctx.dead_stores,
        sidecar,
        ctx.order,
        ctx.decl_of_init,
        ctx.assign_value_of,
        ctx.displacement_orders,
    );
    schedule_short_circuit_frees(ctx, own, sidecar);
    canonicalize_current_home_releases(
        ctx.regions,
        ctx.flow,
        own,
        ctx.order,
        sidecar,
        ctx.decl_of_init,
        ctx.assign_value_of,
        ctx.reassign_orders,
    );
    if !optional_optimizations {
        sidecar.consumed_concat_lhs.fill(None);
    }
    schedule_unchanged_reseat_frees(
        ctx.regions,
        ctx.flow,
        own,
        ctx.projections_of,
        ctx.last_use,
        ctx.order,
        sidecar,
        ctx.decl_of_init,
        ctx.assign_value_of,
    )?;

    sidecar.seal();
    // backend validators: debug-only cleanup-schedule completeness validator (see
    // `cleanup_validation`). Runs after every scheduling pass so the sidecar is
    // final; any broken invariant is a compiler bug, so panic. The path
    // checks run only on bodies the analysis itself found clean (an
    // errored body's best-effort schedule never reaches codegen).
    #[cfg(debug_assertions)]
    {
        let summary = super::cleanup_validation::validate_cleanup(
            ctx.regions,
            ctx.flow,
            ctx.pool,
            own,
            sidecar,
            ctx.reassign_orders,
            !_sink.has_errors(),
        );
        sidecar.validation = Some(summary);
    }
    sidecar.seal();
    Ok(())
}

/// Document-order rank: the build's emission stamp
/// (`Flow::order_of`) — parents before children in source position,
/// dead continuations emitted in place. Replaces the old TIR pre-order
/// `program_order` scan; the Flow builder stamps every instruction
/// exactly once while lowering, so no second walk is needed.
pub(crate) fn document_rank(flow: &Flow, r: ValueId) -> u32 {
    flow.order_of(r).unwrap_or(0)
}

/// P5 (final spec §3.2): an owner's destruction is deferred to the
/// last use of any projection of it. Returns the later of the owner's
/// own `anchor` and its projections' last uses by program order. A
/// projection that is never read defers nothing — no one can observe
/// the buffer through it.
///
/// A projection's final use lives in the view-liveness table
/// (`view_last_use`), never in `last_use`: a view is consumed by its
/// binding/assign, not Var-read, so the owner-at-read-keyed table has
/// no entry for it. Reading only `last_use` let a base's destruction
/// anchor at a branch exit that fires before a reseated view's final
/// use (view-protection UAF). Type-agnostic — the tables are keyed by
/// view instruction, so strview/bytesview and future slice[T]/list[T]/
/// map[K][V] views defer their bases identically.
pub(crate) fn defer_anchor(
    anchor: ValueId,
    owner: &Owner,
    projections_of: &HashMap<Owner, Vec<ValueId>>,
    last_use: &HashMap<ValueId, ValueId>,
    view_last_use: &[Option<ValueId>],
    order: &[u32],
) -> ValueId {
    defer_anchor_where(
        anchor,
        owner,
        projections_of,
        last_use,
        view_last_use,
        order,
        |_| true,
    )
}

pub(crate) fn defer_anchor_where(
    anchor: ValueId,
    owner: &Owner,
    projections_of: &HashMap<Owner, Vec<ValueId>>,
    last_use: &HashMap<ValueId, ValueId>,
    view_last_use: &[Option<ValueId>],
    order: &[u32],
    include: impl Fn(ValueId) -> bool,
) -> ValueId {
    let rank = |r: ValueId| order.get(r.index()).copied().unwrap_or(0);
    let mut best = anchor;
    if let Some(views) = projections_of.get(owner) {
        for &view in views {
            let uses = last_use
                .get(&view)
                .copied()
                .into_iter()
                .chain(Ownership::dense_get(view_last_use, view));
            for read in uses {
                if include(read) && rank(read) > rank(best) {
                    best = read;
                }
            }
        }
    }
    best
}

/// Collect the init/value `ValueId` of every `VarDecl`/`Assign`/
/// `Destructure` in the body — the "named" producers whose Free is
/// owned by the last-use / dead-store / `free_on_reassign` / loop-exit
/// pass; the anon-temp pass skips them to avoid a double-free. Driven
/// from Flow IR steps: declarations are always stepped, and block
/// iteration covers arms and nested positions with no statement
/// recursion (the old match-descent machinery is unnecessary). Unlike a
/// `current_owner.values()` derivation this static set is merge-immune:
/// a temp reassigned inside a loop body is statically the loop-body
/// `Assign`'s value regardless of any loop-merge state.
pub(crate) fn collect_named_inits(regions: &FlowRegions, flow: &Flow) -> HashSet<ValueId> {
    let mut set = HashSet::new();
    for b in flow.forward_order() {
        for step in flow.block_steps(b) {
            match regions.inst(step.inst).tag {
                TirTag::VarDecl => {
                    set.insert(regions.var_decl_view(step.inst).initializer);
                }
                TirTag::Assign => {
                    set.insert(regions.assign_view(step.inst).value);
                }
                TirTag::Destructure => {
                    // M10: a destructured rhs is "named" by the
                    // destructure — the anon-temp pass must skip it or
                    // it would schedule a whole-struct Free on top of
                    // the field moves (double-free).
                    set.insert(regions.destructure_view(step.inst).rhs);
                }
                _ => {}
            }
        }
    }
    set
}

/// Every `Return`/`ReturnVoid` in the walk's block order (document
/// order). The promotion-free return epilogue anchors a free at each
/// one, so an early-exit path cannot bypass a promotion buffer's single
/// normal anchor. Driven from Flow IR terminators: a return is a
/// terminator payload, and the walk order covers returns inside match
/// arms and nested positions with no statement recursion.
pub(crate) fn collect_return_stmts(flow: &Flow, block_order: &[BlockId], out: &mut Vec<ValueId>) {
    for &b in block_order {
        match flow.term(b) {
            Terminator::Return { .. } | Terminator::ReturnVoid => {
                if let Some(p) = flow.term_payload(b) {
                    out.push(p);
                }
            }
            _ => {}
        }
    }
}

/// Snapshot the owners still `Valid` at a return — regions the function
/// must destroy on that exit path (see `Ownership::return_epilogue`).
/// The returned value itself is already `Moved` by `analyze_return`,
/// so it is naturally excluded; inout-escape owners are excluded too —
/// they leave through the write-back pointer, not through destruction.
/// Owners whose producer is ranked AFTER the return's own expression
/// subtree are also dropped: a value produced lexically later than the
/// return cannot exist when it executes. Such owners only appear `Valid`
/// here because loop convergence re-walks seed body-local owners from
/// the backedge state (`merge_non_monotone`). Unseated producers must
/// dominate the return. A named home may carry an earlier iteration's
/// generation, but its declaration must also dominate the return.
pub(crate) fn record_return_epilogue(
    regions: &FlowRegions,
    flow: &ryo_core::flow::Flow,
    own: &mut Ownership,
    return_stmt: ValueId,
) {
    // Rank table, built once per function and cached on `Ownership` —
    // loop convergence re-walks Returns, and rebuilding the per-
    // function Vec for each one is pure waste. The rank is the
    // Flow builder's emission stamp (see `document_rank`).
    if own.order.is_empty() {
        own.order = (0..regions.len() as u32)
            .map(|i| {
                if i == 0 {
                    0
                } else {
                    document_rank(flow, ValueId::from_raw(i))
                }
            })
            .collect();
    }
    let order = &own.order;
    let rank = |r: ValueId| order.get(r.index()).copied().unwrap_or(0);
    let return_block = flow.term_block_of(return_stmt);
    let dominators = return_block.map(|_| Dominators::new(flow));
    // The return's operand subtree is contiguous in the build's
    // emission order, and the operand's own step is stamped LAST in
    // it — so the subtree's max rank is the value step's stamp. No
    // TIR operand recursion.
    let ret_rank = match regions.inst(return_stmt).data {
        ryo_core::tir::TirData::UnOp(value) => {
            flow.step_of(value).map(|s| rank(s.inst)).unwrap_or(0)
        }
        _ => rank(return_stmt),
    };

    let mut owner_homes = HashMap::new();
    for (home, owner) in &own.current_owner {
        owner_homes.insert(owner.value(flow), *home);
    }
    for step in &flow.steps {
        let Some(write) = step.facts.write else {
            continue;
        };
        let value = match flow.values().inst(step.inst).tag {
            TirTag::VarDecl => flow.values().var_decl_view(step.inst).initializer,
            TirTag::Assign => flow.values().assign_view(step.inst).value,
            _ => continue,
        };
        owner_homes.entry(value).or_insert(write.place);
    }
    let home_dominates_return = |home: &ryo_core::flow::PlaceId| {
        if matches!(flow.place(*home), ryo_core::flow::Place::Param { .. }) {
            return true;
        }
        let declaration = Owner(*home).value(flow);
        match (
            flow.step_block_of(declaration)
                .or_else(|| flow.term_block_of(declaration)),
            return_block,
            &dominators,
        ) {
            (Some(declaration), Some(return_block), Some(dominators)) => {
                dominators.dominates(declaration, return_block)
            }
            _ => false,
        }
    };
    let mut live: Vec<Owner> = own
        .states
        .iter()
        .filter(|(o, s)| {
            if !matches!(s, OwnerState::Valid) || inout_escape_owner(own, **o) {
                return false;
            }
            match o.inst_value(flow) {
                // Params predate every statement.
                None => true,
                Some(r) if rank(r) > ret_rank => false,
                Some(_)
                    if owner_homes.get(&o.value(flow)).is_some_and(|home| {
                        own.current_owner.contains_key(home) && home_dominates_return(home)
                    }) =>
                {
                    true
                }
                Some(r) => match (
                    flow.step_block_of(r).or_else(|| flow.term_block_of(r)),
                    return_block,
                    &dominators,
                ) {
                    (Some(producer), Some(return_block), Some(dominators)) => {
                        dominators.dominates(producer, return_block)
                    }
                    _ => true,
                },
            }
        })
        .map(|(o, _)| *o)
        .collect();
    // Sorted for deterministic sidecar emission order.
    live.sort_by_key(owner_sort_key);
    if !live.is_empty() {
        own.return_epilogue.push((return_stmt, live));
    }
}

/// Build the complete reverse-use table, retaining every occurrence.
pub(crate) fn find_consumers(flow: &Flow) -> HashMap<ValueId, Vec<ValueId>> {
    let mut consumer_of: HashMap<ValueId, Vec<ValueId>> = HashMap::new();
    for raw in 1..flow.values().len() as u32 {
        let value = ValueId::from_raw(raw);
        for site in flow.uses_of(value) {
            consumer_of.entry(value).or_default().push(site.user);
        }
    }
    for index in 0..flow.values().params().len() {
        let value = ValueId::param(index);
        for site in flow.uses_of(value) {
            consumer_of.entry(value).or_default().push(site.user);
        }
    }
    consumer_of
}
