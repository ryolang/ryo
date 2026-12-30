//! Displacement at replacement writes: a generation-ending write (an
//! `Assign` reseat — `free_on_reassign` / the consumed-concat family)
//! establishes the NEW generation but is NOT a release; the old
//! generation needs its displacement release. The ownership walk
//! records the release (`free_on_reassign`) and the hazard (`Mutate`)
//! TOGETHER, so the hazard is the corruption-proof evidence: a Mutate
//! hazard whose site names no release for the displaced owner (and no
//! consumed concat, which moves the old buffer into the result
//! instead) means the old generation's release was removed while the
//! write stays — a leak the schedule must not contain. See the
//! `ownership::cleanup_validation` module header for the event model.

use super::super::HazardKind;
use super::{Ctx, ValidationSummary};

/// One pass over the walk-recorded hazards: every generation-ending
/// write names its displacement release (or a consumed concat that
/// moves the old buffer into the in-place result).
pub(crate) fn validate_displacement(ctx: &Ctx<'_>, summary: &mut ValidationSummary) {
    for &(owner, site, kind) in &ctx.own.owner_hazards {
        if !matches!(kind, HazardKind::Mutate) {
            continue;
        }
        summary.displacements += 1;
        let expected = ctx
            .flow
            .step_of(site)
            .and_then(|step| step.facts.write)
            .filter(|write| owner == super::super::Owner(write.place))
            .and_then(|write| {
                ctx.own
                    .generation_before_write
                    .get(&site)
                    .filter(|generations| {
                        generations.len() > 1 || ctx.own.replaced_read_homes.contains(&write.place)
                    })
            })
            .cloned()
            .unwrap_or_else(|| super::super::GenerationSet::from([owner.value(ctx.flow)]));
        let free = ctx
            .sidecar
            .free_on_reassign
            .get(site.index())
            .copied()
            .flatten();
        let home = ctx.flow.step_of(site).and_then(|step| step.facts.write);
        let released = |generation| {
            free == Some(generation)
                || ctx.sidecar.drops.iter().any(|drop| {
                    drop.position == ryo_core::flow::DropPosition::BeforeStep { inst: site }
                        && ((drop.target == generation && drop.binding.is_none())
                            || home.is_some_and(|write| drop.binding == Some(write.place)))
                })
        };
        let consumed = ctx
            .sidecar
            .consumed_concat_lhs
            .get(site.index())
            .copied()
            .flatten()
            .is_some();
        debug_assert!(
            consumed || expected.iter().copied().all(released),
            "displacement: the reassign at {site:?} displaces {owner:?} but names no release for every generation in {expected:?}"
        );
    }
}
