//! The cleanup-event model: [`Event`] / [`EventKind`] (one executable
//! fact that discharges or releases a generation — see the
//! `ownership::cleanup_validation` module header for the taxonomy) and
//! [`collect_events`], the single collector that turns the sidecar's
//! scheduled destructions, displacement releases, and walk-recorded
//! transfers into per-place event lists at resolved firing points.

use super::super::FlowRegions;
use super::super::{
    Ownership, flow_owner_place, parameter_backed_saved_read_home, parameter_owner_place,
};
use super::{TargetPlaces, position_points};
use ryo_core::flow::ValueId;
use ryo_core::flow::fire_points::{FirePoint as Point, FirePoints};
use ryo_core::flow::{DropPosition, Flow, Place, PlaceId, Terminator};
use ryo_core::ownership::FunctionSidecar;
use ryo_core::tir::TirTag;
use ryo_core::types::InternPool;
use std::collections::HashMap;
#[derive(Clone, Copy, Debug)]
pub(crate) struct Event {
    pub(crate) point: Point,
    pub(crate) target: ValueId,
    pub(crate) kind: EventKind,
    pub(crate) pos: DropPosition,
    pub(crate) exact: bool,
    /// The single generation released here, when seat analysis proves it.
    pub(crate) generation: Option<ValueId>,
    /// Sub-identity for FIELD-targeted releases: two events naming
    /// different fields of one aggregate (or a field and the whole)
    /// free DIFFERENT buffers — never a double-free pair. `None` = the
    /// whole-place identity.
    pub(crate) field: Option<ValueId>,
}

/// The event taxonomy (see the module header). `Destroy`/`Displace`/
/// `PromoRelease` are releases; the `Transfer*`/`Consume` kinds are
/// transfers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventKind {
    /// A static produced value with no allocation to destroy.
    StaticNoop,
    /// A scheduled `DropOp` destruction.
    Destroy,
    /// `free_on_reassign` / `field_free_on_reassign`: the old content's
    /// release at a replacement store (fires before the write).
    Displace,
    /// A promotion-buffer free — a distinct allocation identity from
    /// the borrowed original; a promo release covers only the promoted
    /// copy.
    PromoRelease,
    /// Ownership moved out through a `Return` (a `Move` hazard at a
    /// return site).
    TransferReturn,
    /// Ownership moved out through a move argument or a match consume.
    TransferCall,
    /// Ownership moves into different in-function storage, including an
    /// in-place consuming concat.
    Consume,
    /// Ownership leaves the source obligation for distinct in-function storage.
    TransferStorage,
    /// An inout param's seated value leaves through the write-back
    /// pointer at a function exit.
    TransferInoutWriteback,
    /// A by-value match arm read: ownership moves into the match
    /// result — a transfer IN (the result's release frees the buffer
    /// later, in this function).
    TransferArm,
}

impl Event {
    /// Releases free the buffer in this function (double-discharge
    /// relevant).
    pub(crate) fn is_release(&self) -> bool {
        matches!(
            self.kind,
            EventKind::Destroy | EventKind::Displace | EventKind::PromoRelease
        )
    }

    /// Transfers OUT of the current storage obligation, whether ownership
    /// leaves this function or moves into distinct in-function storage.
    /// A release on either side is a violation (freeing storage whose
    /// ownership left, or freeing it twice).
    pub(crate) fn is_transfer_out(&self) -> bool {
        matches!(
            self.kind,
            EventKind::TransferReturn
                | EventKind::TransferCall
                | EventKind::TransferStorage
                | EventKind::TransferInoutWriteback
        )
    }
}

/// The identity ValueId of a place (for synthetic events' targets).
fn scrutinee_owner_ref(flow: &Flow, place: PlaceId) -> ValueId {
    match flow.place(place) {
        Place::Param { index, .. } => ValueId::param(*index as usize),
        Place::Local { decl, .. }
        | Place::Token { inst: decl, .. }
        | Place::Temp { producer: decl, .. }
        | Place::MatchResult {
            match_inst: decl, ..
        }
        | Place::LoopVar {
            loop_inst: decl, ..
        }
        | Place::View { producer: decl, .. } => *decl,
    }
}

/// The tag of a target for diagnostics — param sentinels have no
/// instruction (their "tag" is their identity).
pub(crate) fn tag_of(regions: &FlowRegions, target: ValueId) -> String {
    if target.is_param() {
        return format!("{target:?} (param)");
    }
    format!("{:?}", regions.inst(target).tag)
}

/// The sub-identity of a field-targeted release: the target itself when
/// it is a `FieldAccess` chain (one identity per field), else `None`
/// (the whole place).
pub(crate) fn field_key(regions: &FlowRegions, target: ValueId) -> Option<ValueId> {
    if target.is_param() {
        return None;
    }
    matches!(regions.inst(target).tag, TirTag::FieldAccess).then_some(target)
}

/// All cleanup events per resolved place: scheduled destructions, the
/// sidecar's displacement releases (minus the consumed-concat slots,
/// whose free codegen skips — modelled as `Consume` transfers instead),
/// and the walk-recorded transfers (`Move` hazards at return/call/match
/// sites; inout write-backs at every exit). Events whose anchor can
/// never fire (a payload on an all-diverging construct) are dropped; an
/// IfStmt payload yields one event per non-diverging arm continuation.
/// Promotion frees stay resolution-only here (their pairing checks land
/// with the promo identity work) — see the header.
pub(crate) fn collect_events(
    regions: &FlowRegions,
    places: &TargetPlaces,
    flow: &Flow,
    fire_points: &FirePoints,
    sidecar: &FunctionSidecar,
    own: &Ownership,
    pool: &InternPool,
) -> HashMap<PlaceId, Vec<Event>> {
    let storage = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, sidecar, pool)
        .expect("cleanup storage and positions resolve before event collection");
    collect_events_with_plan(regions, places, flow, fire_points, sidecar, &storage, own)
}

pub(crate) fn collect_events_with_plan(
    regions: &FlowRegions,
    places: &TargetPlaces,
    flow: &Flow,
    fire_points: &FirePoints,
    sidecar: &FunctionSidecar,
    storage: &ryo_core::flow::cleanup::CleanupPlan,
    own: &Ownership,
) -> HashMap<PlaceId, Vec<Event>> {
    let mut collector = EventCollector {
        regions,
        places,
        flow,
        fire_points,
        out: HashMap::new(),
    };
    collector.collect_drops(sidecar, storage);
    collector.collect_displacement_releases(sidecar);
    collector.collect_consumed_concat_transfers(sidecar);
    collector.collect_walk_transfers(sidecar);
    collector.collect_adoptions();
    collector.collect_inout_writebacks(own);
    collector.collect_promotion_releases(sidecar);
    collector.out
}

/// Collect events in the same source order used by validation. Keeping
/// the resolved places and deduplication rule here ensures every source
/// uses the same event identity.
struct EventCollector<'a> {
    regions: &'a FlowRegions<'a>,
    places: &'a TargetPlaces,
    flow: &'a Flow,
    fire_points: &'a FirePoints<'a>,
    out: HashMap<PlaceId, Vec<Event>>,
}

impl EventCollector<'_> {
    fn push(&mut self, place: PlaceId, event: Event) {
        let list = self.out.entry(place).or_default();
        // Same (point, target, kind) twins collapse (the designed
        // double-anchor is one obligation at one point). AfterEdge
        // events also need their exact edge: one predecessor terminator
        // can release the same target on different successors.
        if !list.iter().any(|e| {
            let same_position = match (e.pos, event.pos) {
                (
                    DropPosition::AfterEdge {
                        from: existing_from,
                        to: existing_to,
                    },
                    DropPosition::AfterEdge { from, to },
                ) => existing_from == from && existing_to == to,
                (DropPosition::AfterEdge { .. }, _) | (_, DropPosition::AfterEdge { .. }) => false,
                _ => true,
            };
            same_position
                && e.point == event.point
                && e.target == event.target
                && e.kind == event.kind
        }) {
            list.push(event);
        }
    }

    fn resolved_place(&self, target: ValueId) -> Option<PlaceId> {
        let place = self.places.place(self.flow, target)?;
        (place.0 != u32::MAX).then_some(place)
    }

    fn collect_drops(
        &mut self,
        sidecar: &FunctionSidecar,
        storage: &ryo_core::flow::cleanup::CleanupPlan,
    ) {
        let regions = self.regions;
        let fire_points = self.fire_points;
        let analysis = ryo_core::flow::SeatAnalysis::analyze(self.flow, sidecar).ok();
        for release in &storage.releases {
            let fp = &sidecar.drops[release.drop];
            let actual = match release.storage {
                ryo_core::flow::cleanup::ReleaseStorage::Binding(place) => Some(place),
                ryo_core::flow::cleanup::ReleaseStorage::Value(target) => {
                    self.places.place(self.flow, target)
                }
            };
            let Some(place) = actual else {
                continue;
            };
            if place.0 == u32::MAX {
                continue; // unresolvable target group — check (b) handles
            }
            let exact = super::position_exact(fire_points, release.position);
            self.push(
                place,
                Event {
                    point: release.point,
                    target: fp.target,
                    kind: if release.storage.is_static_noop(regions) {
                        EventKind::StaticNoop
                    } else {
                        EventKind::Destroy
                    },
                    pos: release.position,
                    exact,
                    generation: analysis.as_ref().and_then(|analysis| {
                        let generations = match (release.storage, fp.binding) {
                            (ryo_core::flow::cleanup::ReleaseStorage::Binding(home), None) => {
                                analysis.current_generations_at(release.point, home).ok()?
                            }
                            _ => analysis
                                .release_generations_at(release.point, place, fp)
                                .ok()?,
                        };
                        (generations.len() == 1)
                            .then(|| generations.iter().next().copied().expect("one generation"))
                    }),
                    field: field_key(regions, fp.target),
                },
            );
        }
    }

    fn collect_displacement_releases(&mut self, sidecar: &FunctionSidecar) {
        let regions = self.regions;
        let fire_points = self.fire_points;
        // Displacement releases: the old content's free at a replacement
        // store. A consumed-concat Assign skips its `free_on_reassign` free
        // at codegen (the buffer is consumed in place) — those slots become
        // `Consume` transfers, not releases.
        for (slot, target) in sidecar.free_on_reassign.iter().enumerate() {
            let Some(target) = *target else { continue };
            if sidecar.consumed_concat_lhs[slot].is_some() {
                continue;
            }
            let Some(place) = self.resolved_place(target) else {
                continue;
            };
            let inst = ValueId::from_raw(slot as u32);
            for (point, exact) in position_points(fire_points, DropPosition::BeforeStep { inst }) {
                self.push(
                    place,
                    Event {
                        point,
                        target,
                        kind: EventKind::Displace,
                        pos: DropPosition::BeforeStep { inst },
                        exact,
                        generation: None,
                        field: field_key(regions, target),
                    },
                );
            }
        }
        for (slot, target) in sidecar.field_free_on_reassign.iter().enumerate() {
            let Some(target) = *target else { continue };
            let Some(place) = self.resolved_place(target) else {
                continue;
            };
            let inst = ValueId::from_raw(slot as u32);
            for (point, exact) in position_points(fire_points, DropPosition::BeforeStep { inst }) {
                self.push(
                    place,
                    Event {
                        point,
                        target,
                        kind: EventKind::Displace,
                        pos: DropPosition::BeforeStep { inst },
                        exact,
                        generation: None,
                        field: field_key(regions, target),
                    },
                );
            }
        }
    }

    fn collect_consumed_concat_transfers(&mut self, sidecar: &FunctionSidecar) {
        let fire_points = self.fire_points;
        // Consumed-concat transfers: codegen skips the displacement free
        // for a consumed-concat Assign — the old lhs buffer's ownership
        // moves INTO the in-place concat result. The old buffer is the
        // slot's `free_on_reassign` target (the consumed_concat slot names
        // the concat itself, for codegen's in-place decision).
        for (slot, value) in sidecar.consumed_concat_lhs.iter().enumerate() {
            let Some(_concat) = *value else { continue };
            let Some(target) = sidecar.free_on_reassign[slot] else {
                continue;
            };
            let Some(place) = self.resolved_place(target) else {
                continue;
            };
            let inst = ValueId::from_raw(slot as u32);
            for (point, exact) in position_points(fire_points, DropPosition::BeforeStep { inst }) {
                self.push(
                    place,
                    Event {
                        point,
                        target,
                        kind: EventKind::Consume,
                        pos: DropPosition::BeforeStep { inst },
                        exact,
                        generation: None,
                        field: None,
                    },
                );
            }
        }
    }

    fn collect_walk_transfers(&mut self, sidecar: &FunctionSidecar) {
        let regions = self.regions;
        let flow = self.flow;
        let fire_points = self.fire_points;
        // Walk-recorded transfers. `Move` hazards discharge the owner's
        // obligation at the hazard's resolved point; `InoutPass`/`Mutate`
        // hazards do not (see `Ownership::owner_hazards`).
        for transfer in &sidecar.transfers {
            let site = transfer.site;
            let place = transfer.source;
            if place.0 == u32::MAX {
                continue;
            }
            // Only consumes that move ownership OUT of this function (or
            // into DIFFERENT un-unioned storage) are transfers. Ordinary
            // binding seating and match adoptions continue the identity
            // inside ONE union; parameter-backed and self-home read moves
            // consume into a distinct destination owner. Return sites transfer at
            // the return block's terminator point (after operand evaluation,
            // before the exit). Call sites transfer at the statement boundary.
            let binding_value = match regions.inst(site).tag {
                TirTag::VarDecl => Some(regions.var_decl_view(site).initializer),
                TirTag::Assign => Some(regions.assign_view(site).value),
                _ => None,
            };
            let distinct_home_read = binding_value.is_some_and(|value| {
                flow.step_of(value)
                    .is_some_and(|step| step.facts.read == Some(transfer.source))
            });
            let (kind, resolved): (EventKind, Vec<(Point, bool)>) = match regions.inst(site).tag {
                TirTag::Return | TirTag::ReturnVoid => (
                    EventKind::TransferReturn,
                    position_points(fire_points, DropPosition::AfterStep { inst: site }),
                ),
                TirTag::Match => {
                    // An arm-expression by-value read (including an arm
                    // literal): ownership moves into the match result — a
                    // transfer IN at the arm value's producer boundary. The
                    // scrutinee-adoption hazard gets one too; it is
                    // harmless (an earlier IN on the same union — the
                    // synthetic per-match events below keep the switch and
                    // join discharges explicit).
                    let arm_blocks: Vec<_> = if transfer.target.is_param() {
                        flow.joins
                            .iter()
                            .filter(|join| join.result == site)
                            .flat_map(|join| {
                                &flow.join_args[join.args.start as usize..join.args.end as usize]
                            })
                            .filter(|argument| {
                                argument.value == transfer.target
                                    || flow.step_of(argument.value).is_some_and(|step| {
                                        step.facts.read == Some(transfer.source)
                                    })
                            })
                            .map(|argument| argument.source)
                            .collect()
                    } else {
                        flow.step_block_of(transfer.target).into_iter().collect()
                    };
                    (
                        EventKind::TransferArm,
                        arm_blocks
                            .into_iter()
                            .map(|arm_block| {
                                (
                                    Point {
                                        block: arm_block,
                                        ordinal: flow.block_steps(arm_block).len() as u32,
                                    },
                                    true,
                                )
                            })
                            .collect(),
                    )
                }
                TirTag::Call => (
                    EventKind::TransferCall,
                    position_points(fire_points, DropPosition::AfterStep { inst: site }),
                ),
                TirTag::VarDecl | TirTag::Assign
                    if (parameter_owner_place(flow, transfer.target).is_some()
                        || distinct_home_read)
                        && !binding_value.is_some_and(|value| {
                            parameter_backed_saved_read_home(flow, value).is_some()
                        }) =>
                {
                    (
                        EventKind::TransferStorage,
                        position_points(fire_points, DropPosition::AfterStep { inst: site }),
                    )
                }
                // Aggregate seating and union coercion move a field or
                // operand buffer into a different place, not a unioned home,
                // so the source generation is discharged by the move itself
                // (the destination's release frees it recursively). Ordinary
                // binding seating continues the identity in the SAME union
                // and needs no event.
                TirTag::FieldAssign
                | TirTag::StructLit
                | TirTag::EnumLit
                | TirTag::ErrorUnionCoerce => (
                    EventKind::Consume,
                    position_points(fire_points, DropPosition::AfterStep { inst: site }),
                ),
                _ => continue,
            };
            for (point, exact) in resolved {
                self.push(
                    place,
                    Event {
                        point,
                        target: transfer.target,
                        kind,
                        pos: DropPosition::AfterStep { inst: site },
                        exact,
                        generation: None,
                        field: None,
                    },
                );
            }
        }
    }

    fn collect_adoptions(&mut self) {
        let regions = self.regions;
        let flow = self.flow;
        let fire_points = self.fire_points;
        // Adoption: a by-move match's scrutinee content is consumed at the
        // dispatch; a destructure adopts its bound fields into tokens the
        // same way (on binding arms the tokens adopt it — the place union
        // continues it; on non-binding arms there is no payload to
        // release). One synthetic transfer IN per construct: at the switch
        // block terminator for a match, at the destructure statement's
        // boundary for a destructure (the unbound fields are released
        // inline by the destructure itself).
        for (match_inst, token_places) in flow.token_places_iter() {
            if token_places.is_empty() {
                continue;
            }
            let (scrutinee_place, dispatch): (PlaceId, Vec<(Point, bool)>) = match regions
                .inst(match_inst)
                .tag
            {
                TirTag::Match => {
                    let Some(sw_block) = flow.term_block_of(match_inst) else {
                        continue;
                    };
                    let Some(sp) = (match flow.term(sw_block) {
                        Terminator::Switch { scrutinee, .. } => flow_owner_place(flow, *scrutinee)
                            .or_else(|| parameter_owner_place(flow, *scrutinee)),
                        _ => None,
                    }) else {
                        continue;
                    };
                    (
                        sp,
                        vec![(
                            Point {
                                block: sw_block,
                                ordinal: flow.block_steps(sw_block).len() as u32,
                            },
                            true,
                        )],
                    )
                }
                TirTag::Destructure => {
                    let Some(sp) = flow_owner_place(flow, regions.destructure_view(match_inst).rhs)
                        .or_else(|| {
                            parameter_owner_place(flow, regions.destructure_view(match_inst).rhs)
                        })
                    else {
                        continue;
                    };
                    (
                        sp,
                        position_points(fire_points, DropPosition::AfterStep { inst: match_inst }),
                    )
                }
                _ => continue,
            };
            for (point, exact) in dispatch {
                self.push(
                    scrutinee_place,
                    Event {
                        point,
                        target: scrutinee_owner_ref(flow, scrutinee_place),
                        kind: EventKind::TransferArm,
                        pos: DropPosition::AfterStep { inst: match_inst },
                        exact,
                        generation: None,
                        field: None,
                    },
                );
            }
            // An arm-expression by-value read moves the adopted content
            // into the match result: a synthetic transfer IN at the join
            // discharges the token's arm-start adoption on result-flowing
            // arms (statement arms discharge earlier — at their own frees;
            // the scan stops at the first event). The synthetic sub-
            // identity keeps it from pairing with the whole-scrutinee
            // releases (different buffers).
            if let TirTag::Match = regions.inst(match_inst).tag
                && let Some(sw_block) = flow.term_block_of(match_inst)
                && let Terminator::Switch {
                    join: Some(join), ..
                } = flow.term(sw_block)
            {
                self.push(
                    scrutinee_place,
                    Event {
                        point: Point {
                            block: *join,
                            ordinal: 0,
                        },
                        target: scrutinee_owner_ref(flow, scrutinee_place),
                        kind: EventKind::TransferArm,
                        pos: DropPosition::BlockStart { block: *join },
                        exact: true,
                        generation: None,
                        field: Some(match_inst),
                    },
                );
            }
        }
    }

    fn collect_inout_writebacks(&mut self, own: &Ownership) {
        let flow = self.flow;
        // Inout write-backs: whatever is seated in an inout param leaves
        // through the write-back pointer at EVERY exit — a transfer at each
        // return's terminator point.
        for (idx, _) in own
            .inout_str_params
            .iter()
            .enumerate()
            .filter(|(_, inout)| **inout)
        {
            let place = own.param_places[idx];
            for b in flow.forward_order() {
                if !matches!(
                    flow.term(b),
                    Terminator::Return { .. } | Terminator::ReturnVoid
                ) {
                    continue;
                }
                let point = Point {
                    block: b,
                    ordinal: flow.block_steps(b).len() as u32,
                };
                self.push(
                    place,
                    Event {
                        point,
                        target: ValueId::param(idx),
                        kind: EventKind::TransferInoutWriteback,
                        pos: DropPosition::PreTerminator { block: b },
                        exact: true,
                        generation: None,
                        field: None,
                    },
                );
            }
        }
    }

    fn collect_promotion_releases(&mut self, sidecar: &FunctionSidecar) {
        let fire_points = self.fire_points;
        // Promotion-buffer releases: the promoted copy is a
        // DISTINCT identity from the borrowed original — keyed here under
        // the base's place so the double-discharge check relates releases
        // of one buffer (borrowed params carry no callee obligations, so
        // coverage adds nothing; the pairing check is `validate_promo`).
        for pf in &sidecar.promotion_frees {
            let Some(place) = self.resolved_place(pf.base) else {
                continue;
            };
            for (point, exact) in position_points(fire_points, pf.position) {
                self.push(
                    place,
                    Event {
                        point,
                        target: pf.base,
                        kind: EventKind::PromoRelease,
                        pos: pf.position,
                        exact,
                        generation: None,
                        field: None,
                    },
                );
            }
        }
    }
}
