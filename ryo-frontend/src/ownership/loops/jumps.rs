//! Post-walk jump-exit cleanup driven by loop and path membership in Flow.

use super::super::{
    Dominators, FlowRegions, Owner, OwnerState, Ownership, anchored_drops, drop_anchor,
    owner_sort_key,
};
use super::owner_binding_decl;
use ryo_core::flow::{DropOp, DropPosition, Flow, ValueId};
use ryo_core::ownership::FunctionSidecar;
use ryo_core::tir::TirTag;
use ryo_core::types::InternPool;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

pub(crate) struct LoopExitCtx<'a> {
    inside_loop: HashSet<ValueId>,
    has_any: HashSet<ValueId>,
    loop_carried_owners: HashSet<ValueId>,
    reassigned_after_loop_bindings: HashSet<ValueId>,
    read_after_loop_homes: HashSet<ryo_core::flow::PlaceId>,
    sorted_owners: Vec<Owner>,
    doms: &'a OnceCell<Dominators>,
}

impl<'a> LoopExitCtx<'a> {
    fn new(
        regions: &FlowRegions<'a>,
        doms: &'a OnceCell<Dominators>,
        own: &Ownership,
        sidecar: &FunctionSidecar,
        loop_inst: ValueId,
    ) -> Self {
        let inside_loop = regions.loop_body_values(loop_inst);
        let has_any = sidecar.drops.iter().map(|drop| drop.target).collect();
        let mut loop_carried_owners = HashSet::new();
        for block in regions.flow().forward_order() {
            for step in regions.flow().block_steps(block) {
                if !inside_loop.contains(&step.inst)
                    || regions.inst(step.inst).tag != TirTag::Assign
                {
                    continue;
                }
                let view = regions.assign_view(step.inst);
                if regions.declared_before(view.id, loop_inst) {
                    loop_carried_owners.insert(view.value);
                }
            }
        }
        let reassigned_after_loop_bindings = regions
            .following_assignments(loop_inst)
            .into_iter()
            .filter(|site| sidecar.free_on_reassign[site.index()].is_some())
            .filter_map(|site| sidecar.assign_binding[site.index()])
            .collect();
        let flow = regions.flow();
        let loop_rank = flow.order_of(loop_inst).unwrap_or(0);
        let read_after_loop_homes = flow
            .steps
            .iter()
            .filter(|step| {
                !inside_loop.contains(&step.inst)
                    && flow.order_of(step.inst).unwrap_or(0) > loop_rank
            })
            .filter_map(|step| step.facts.read)
            .collect();
        let mut sorted_owners: Vec<Owner> = own.states.keys().copied().collect();
        sorted_owners.sort_by_key(owner_sort_key);
        Self {
            inside_loop,
            has_any,
            loop_carried_owners,
            reassigned_after_loop_bindings,
            read_after_loop_homes,
            sorted_owners,
            doms,
        }
    }
}

pub(crate) fn schedule_loop_exit_frees_in(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
    doms: &OnceCell<Dominators>,
) {
    let mut jumps: Vec<_> = (1..regions.len() as u32)
        .map(ValueId::from_raw)
        .filter(|&value| {
            matches!(regions.inst(value).tag, TirTag::Break | TirTag::Continue)
                && regions.innermost_loop_of(value).is_some()
        })
        .collect();
    jumps.sort_by_key(|&value| flow.order_of(value).unwrap_or(0));
    let mut contexts = HashMap::new();
    for jump_inst in jumps {
        for loop_inst in regions.ancestors(jump_inst).into_iter().filter(|&value| {
            matches!(
                regions.inst(value).tag,
                TirTag::WhileLoop | TirTag::ForRange
            )
        }) {
            contexts
                .entry(loop_inst)
                .or_insert_with(|| LoopExitCtx::new(regions, doms, own, sidecar, loop_inst));
        }
        let loop_inst = regions
            .innermost_loop_of(jump_inst)
            .expect("jump loop ancestry was checked");
        schedule_break_continue_frees(
            regions,
            flow,
            pool,
            own,
            sidecar,
            jump_inst,
            &contexts[&loop_inst],
        );
    }
}

fn schedule_break_continue_frees(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    own: &Ownership,
    sidecar: &mut FunctionSidecar,
    jump_inst: ValueId,
    ctx: &LoopExitCtx<'_>,
) {
    let inside_loop = &ctx.inside_loop;
    let on_path = regions.path_to(jump_inst);
    let mut covers_this_jump = HashSet::new();
    let mut free_inside_loop = HashSet::new();
    for drop in anchored_drops(sidecar) {
        if on_path.contains(&drop_anchor(drop)) {
            covers_this_jump.insert(drop.target);
        }
        if inside_loop.contains(&drop_anchor(drop)) {
            free_inside_loop.insert(drop.target);
        }
    }

    let mut consumed_scrutinees = HashSet::new();
    for &candidate in &on_path {
        if regions.inst(candidate).tag != TirTag::Match {
            continue;
        }
        let view = regions.match_view(candidate);
        let selected_arm = view.arms().enumerate().find_map(|(index, arm)| {
            regions
                .match_arm_values(candidate, index)
                .contains(&jump_inst)
                .then_some(arm)
        });
        let consumes_scrutinee =
            selected_arm.is_some_and(|arm| arm.bindings().any(|binding| !pool.is_copy(binding.ty)));
        if consumes_scrutinee
            && let Some(owner) = own.underlying_owner(view.scrutinee).inst_value(flow)
        {
            consumed_scrutinees.insert(owner);
        }
    }

    let is_break = regions.inst(jump_inst).tag == TirTag::Break;
    for &owner in &ctx.sorted_owners {
        let r = match owner.inst_value(flow) {
            Some(r) => r,
            None => continue,
        };
        if !matches!(own.states.get(&owner), Some(OwnerState::Valid)) {
            continue;
        }
        if consumed_scrutinees.contains(&r) {
            continue;
        }
        let owner_home = owner_binding_decl(regions, r, pool).and_then(|(site, _)| {
            let decl = if regions.inst(site).tag == TirTag::Assign {
                sidecar.assign_binding[site.index()].unwrap_or(site)
            } else {
                site
            };
            flow.local_of_decl(decl).or_else(|| {
                let index = decl.as_param_index()?;
                flow.places
                    .iter()
                    .position(|place| {
                        matches!(place, ryo_core::flow::Place::Param { index: candidate, .. } if *candidate == index)
                    })
                    .map(|index| ryo_core::flow::PlaceId(index as u32))
            })
        });
        if is_break && owner_home.is_some_and(|home| ctx.read_after_loop_homes.contains(&home)) {
            continue;
        }
        if is_break
            && owner_binding_decl(regions, r, pool)
                .and_then(|(site, name)| {
                    if regions.inst(site).tag == TirTag::Assign {
                        sidecar.assign_binding[site.index()].map(|decl| (decl, name))
                    } else {
                        Some((site, name))
                    }
                })
                .is_some_and(|(decl, _)| ctx.reassigned_after_loop_bindings.contains(&decl))
        {
            continue;
        }
        if inside_loop.contains(&r) {
            if !on_path.contains(&r)
                || ctx.loop_carried_owners.contains(&r)
                || covers_this_jump.contains(&r)
            {
                continue;
            }
            sidecar.drops.push(DropOp {
                position: DropPosition::AfterStep { inst: jump_inst },
                target: r,
                binding: None,
                span: regions.span(jump_inst),
            });
            continue;
        }
        if is_break && free_inside_loop.contains(&r) {
            if covers_this_jump.contains(&r) {
                continue;
            }
            sidecar.drops.push(DropOp {
                position: DropPosition::AfterStep { inst: jump_inst },
                target: r,
                binding: None,
                span: regions.span(jump_inst),
            });
            continue;
        }
        if is_break && ctx.has_any.contains(&r) {
            continue;
        }
        if is_break {
            let Some(jump_block) = flow.term_block_of(jump_inst) else {
                continue;
            };
            let producer_block = if flow.match_result(r).is_some() {
                match flow.term_block_of(r).map(|block| *flow.term(block)) {
                    Some(ryo_core::flow::Terminator::Switch {
                        join: Some(join), ..
                    }) => Some(join),
                    _ => None,
                }
            } else {
                flow.step_block_of(r).or_else(|| flow.term_block_of(r))
            };
            let producer_dominates = producer_block.is_some_and(|block| {
                ctx.doms
                    .get_or_init(|| Dominators::new(flow))
                    .dominates(block, jump_block)
            });
            if !producer_dominates {
                continue;
            }
            sidecar.drops.push(DropOp {
                position: DropPosition::AfterStep { inst: jump_inst },
                target: r,
                binding: None,
                span: regions.span(jump_inst),
            });
        }
    }
}
