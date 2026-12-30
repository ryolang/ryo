//! Resolve cleanup storage before machine-code emission.

use super::fire_points::{FirePoint, FirePoints, FireVerdict};
use super::{DropPosition, Flow, PlaceId, ValueId, ValueTable};
use crate::ownership::FunctionSidecar;
use crate::tir::TirTag;
use crate::types::{InternPool, TypeId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseStorage {
    /// Read the path's current contents of this exact declaring binding.
    Binding(PlaceId),
    /// Destroy the produced value, which a later write displaced from its home.
    Value(ValueId),
}

impl ReleaseStorage {
    /// A static producer owns no allocation. A mutable home can still own one.
    pub fn is_static_noop(self, values: &ValueTable) -> bool {
        matches!(self, Self::Value(target) if !target.is_param()
            && matches!(values.inst(target).tag, TirTag::StrConst | TirTag::BytesConst))
    }
}

/// An unbound payload field's concrete storage inside its scrutinee home.
#[derive(Clone, Copy, Debug)]
pub struct PayloadField {
    pub offset: u32,
    pub ty: TypeId,
}

#[derive(Clone, Debug)]
pub struct PayloadRelease {
    pub match_inst: ValueId,
    pub fields: Vec<PayloadField>,
}

/// Storage selection is independent of register caches and active source names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedRelease {
    pub drop: usize,
    pub position: DropPosition,
    pub point: FirePoint,
    pub storage: ReleaseStorage,
}

pub struct CleanupPlan {
    pub releases: Vec<PlannedRelease>,
    pub payloads: Vec<Option<PayloadRelease>>,
}

impl CleanupPlan {
    pub fn releases_for(&self, drop: usize) -> impl Iterator<Item = &PlannedRelease> {
        self.releases
            .iter()
            .filter(move |release| release.drop == drop)
    }

    pub fn resolve(
        flow: &Flow,
        cleanup: &FunctionSidecar,
        pool: &InternPool,
    ) -> Result<Self, String> {
        cleanup.require_analysis(flow, pool)?;
        let analysis = super::seats::SeatAnalysis::analyze(flow, cleanup)?;
        let points = FirePoints::new(flow);
        let mut releases = Vec::new();
        let mut payloads = Vec::with_capacity(cleanup.drops.len());
        let mut payload_arms = std::collections::HashMap::new();
        for term in &flow.terms {
            if let super::Terminator::Switch {
                match_inst,
                scrutinee,
                arms,
                ..
            } = *term
            {
                for (arm, index) in arms.as_range().enumerate() {
                    payload_arms.insert(
                        (super::BlockId(flow.extra[index]), scrutinee),
                        (match_inst, arm),
                    );
                }
            }
        }
        for (index, drop) in cleanup.drops.iter().enumerate() {
            let payload = payload_release(flow, pool, &payload_arms, drop);
            let force = payload
                .as_ref()
                .filter(|payload| !payload.fields.is_empty())
                .map(|_| payload_storage(flow, drop));
            payloads.push(payload);
            if let super::DropPosition::AfterEdge { .. } = drop.position {
                let FireVerdict::Resolved(point) = points.resolve(drop.position) else {
                    return Err(format!("unresolved cleanup position {:?}", drop.position));
                };
                plan_exact_point(
                    flow,
                    &analysis,
                    index,
                    drop,
                    point,
                    drop.position,
                    &mut releases,
                    force,
                )?;
            } else {
                match points.resolve(drop.position) {
                    FireVerdict::Resolved(point) | FireVerdict::NonExact(point) => {
                        plan_point(
                            flow,
                            &analysis,
                            index,
                            drop,
                            point,
                            drop.position,
                            &mut releases,
                            force,
                        )?;
                    }
                    FireVerdict::ResolvedPerArm(points) => {
                        for point in points {
                            let position = DropPosition::BlockStart { block: point.block };
                            plan_point(
                                flow,
                                &analysis,
                                index,
                                drop,
                                point,
                                position,
                                &mut releases,
                                force,
                            )?;
                        }
                    }
                    FireVerdict::Unresolved => {
                        return Err(format!("unresolved cleanup position {:?}", drop.position));
                    }
                }
            }
        }
        for release in &cleanup.promotion_frees {
            if matches!(points.resolve(release.position), FireVerdict::Unresolved) {
                return Err(format!(
                    "unresolved promotion position {:?}",
                    release.position
                ));
            }
        }
        releases.sort_by_key(|release| (release.point, release.drop));
        releases.dedup();
        Ok(Self { releases, payloads })
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_exact_point(
    flow: &Flow,
    analysis: &super::seats::SeatAnalysis,
    index: usize,
    drop: &super::DropOp,
    point: FirePoint,
    position: DropPosition,
    releases: &mut Vec<PlannedRelease>,
    force: Option<ReleaseStorage>,
) -> Result<(), String> {
    if let DropPosition::AfterEdge { from, to } = position
        && let super::Terminator::Switch {
            match_inst, arms, ..
        } = flow.term(from)
        && arms.as_range().any(|index| super::BlockId(flow.extra[index]) == to)
        && flow.token_places(*match_inst).iter().any(|place| {
            matches!(flow.place(*place), super::Place::Token { inst, .. } if *inst == drop.target)
        })
    {
        return Err(format!(
            "payload token cleanup must use its arm BlockStart, not {position:?}"
        ));
    }
    let options = analysis.storage_options_at(point, drop)?;
    push_options(
        flow.values(),
        index,
        drop,
        point,
        position,
        options,
        releases,
        force,
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_point(
    flow: &Flow,
    analysis: &super::seats::SeatAnalysis,
    index: usize,
    drop: &super::DropOp,
    point: FirePoint,
    position: DropPosition,
    releases: &mut Vec<PlannedRelease>,
    force: Option<ReleaseStorage>,
) -> Result<(), String> {
    let options = analysis.storage_options_at(point, drop)?;
    if point.ordinal != 0 || flow.predecessors(point.block).is_empty() || options.len() == 1 {
        return push_options(
            flow.values(),
            index,
            drop,
            point,
            position,
            options,
            releases,
            force,
        );
    }
    for predecessor in flow.predecessors(point.block) {
        let edge = FirePoint {
            block: *predecessor,
            ordinal: flow.block_steps(*predecessor).len() as u32,
        };
        let edge_options = analysis.storage_options_at(edge, drop)?;
        if edge_options.len() != 1
            && !has_exact_alternative(drop, &edge_options)
            && edge_options
                .iter()
                .flatten()
                .any(|storage| !storage.is_static_noop(flow.values()))
        {
            let operation = match drop.target.as_param_index() {
                Some(index) => format!("parameter {index}"),
                None => format!("{:?}", flow.values().inst(drop.target).tag),
            };
            return Err(format!(
                "noncanonical cleanup choices for target {:?} ({operation}) at {point:?}: entry {options:?}, edge {edge:?} {edge_options:?}; {drop:?}",
                drop.target
            ));
        }
        push_options(
            flow.values(),
            index,
            drop,
            edge,
            DropPosition::AfterEdge {
                from: *predecessor,
                to: point.block,
            },
            edge_options,
            releases,
            force,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_options(
    values: &ValueTable,
    index: usize,
    drop: &super::DropOp,
    point: FirePoint,
    position: DropPosition,
    options: Vec<Option<ReleaseStorage>>,
    releases: &mut Vec<PlannedRelease>,
    force: Option<ReleaseStorage>,
) -> Result<(), String> {
    if options.len() > 1
        && options
            .iter()
            .flatten()
            .any(|storage| !storage.is_static_noop(values))
    {
        return Err(format!(
            "noncanonical cleanup choices for target {:?} at {point:?}: {options:?}; {drop:?}",
            drop.target
        ));
    }
    for storage in options.into_iter().flatten().chain(force) {
        releases.push(PlannedRelease {
            drop: index,
            position,
            point,
            storage,
        });
    }
    Ok(())
}

fn has_exact_alternative(drop: &super::DropOp, options: &[Option<ReleaseStorage>]) -> bool {
    options.iter().flatten().any(|storage| {
        matches!(storage, ReleaseStorage::Value(target) if *target == drop.target && !target.is_param())
    })
}

fn payload_storage(flow: &Flow, drop: &super::DropOp) -> ReleaseStorage {
    if let Some(home) = drop.binding {
        return ReleaseStorage::Binding(home);
    }
    if let Some(home) = flow.local_of_decl(drop.target) {
        return ReleaseStorage::Binding(home);
    }
    if let Some(index) = drop.target.as_param_index()
        && let Some(home) = flow.places.iter().enumerate().find_map(|(place, value)| {
            matches!(value, super::Place::Param { index: candidate, .. } if *candidate == index)
                .then_some(PlaceId(place as u32))
        })
    {
        return ReleaseStorage::Binding(home);
    }
    ReleaseStorage::Value(drop.target)
}

fn payload_release(
    flow: &Flow,
    pool: &InternPool,
    payload_arms: &std::collections::HashMap<(super::BlockId, ValueId), (ValueId, usize)>,
    drop: &super::DropOp,
) -> Option<PayloadRelease> {
    let DropPosition::BlockStart { block } = drop.position else {
        return None;
    };
    payload_arms
        .get(&(block, drop.target))
        .map(|&(match_inst, arm_index)| {
            let view = flow.values().match_view(match_inst);
            let arm = view
                .arms()
                .nth(arm_index)
                .expect("Flow arm matches TIR payload");
            let ty = flow.values().inst(view.scrutinee).ty;
            let fields = match arm.discriminant {
                crate::tir::Discriminant::Variant(index) => pool
                    .enum_view(ty)
                    .variants()
                    .nth(index as usize)
                    .expect("typed variant")
                    .fields
                    .to_vec(),
                _ => pool.struct_view(ty).fields.to_vec(),
            };
            PayloadRelease {
                match_inst,
                fields: fields
                    .into_iter()
                    .filter(|field| {
                        pool.needs_drop(field.ty)
                            && !arm
                                .bindings()
                                .any(|binding| binding.field_index == field.idx)
                    })
                    .map(|field| PayloadField {
                        offset: field.offset,
                        ty: field.ty,
                    })
                    .collect(),
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::DropOp;
    use crate::span::Span;
    use crate::tir::{BindingId, ParamMode, TirBuilder, TirData, TirParam, TirRef};

    fn checked_cleanup_for(flow: &Flow, pool: &InternPool) -> FunctionSidecar {
        let mut cleanup = FunctionSidecar::for_analysis(flow, pool).expect("analysis cleanup");
        cleanup.seal();
        cleanup
    }

    fn sum_fixture() -> (Flow, InternPool, TirRef, TirRef) {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let int = pool.int();
        let mut builder = TirBuilder::new(main, vec![], int, Span::EMPTY);
        let one = builder.int_const(1, int, Span::EMPTY);
        let two = builder.int_const(2, int, Span::EMPTY);
        let sum = builder.binary(TirTag::IAdd, int, one, two, Span::EMPTY);
        let three = builder.int_const(3, int, Span::EMPTY);
        let four = builder.int_const(4, int, Span::EMPTY);
        let other = builder.binary(TirTag::IAdd, int, three, four, Span::EMPTY);
        let ret = builder.unary(TirTag::Return, int, other, Span::EMPTY);
        let tir = builder.finish(&[sum, ret]);
        (Flow::build(&tir, &pool), pool, sum, other)
    }

    #[test]
    fn cleanup_rejects_a_different_flow_version_and_preserves_the_original() {
        let (flow, pool, sum, other) = sum_fixture();
        let cleanup = checked_cleanup_for(&flow, &pool);
        let sum = ValueId::from_tir(sum);
        let updated = flow
            .transform()
            .replace_value(
                ValueId::from_tir(other),
                TirData::BinOp { lhs: sum, rhs: sum },
            )
            .finish(&pool)
            .expect("valid replacement");
        let error = CleanupPlan::resolve(&updated, &cleanup, &pool)
            .err()
            .expect("old cleanup cannot serve a new Flow identity");
        assert!(error.contains("different Flow version"), "{error}");
        CleanupPlan::resolve(&flow, &cleanup, &pool).expect("original cleanup remains usable");
    }

    #[test]
    fn unsealed_or_edited_cleanup_is_rejected_before_dense_indexing() {
        let (flow, pool, ..) = sum_fixture();
        let unsealed = FunctionSidecar::for_analysis(&flow, &pool).expect("analysis cleanup");
        let error = CleanupPlan::resolve(&flow, &unsealed, &pool)
            .err()
            .expect("unsealed cleanup must be rejected");
        assert!(error.contains("changed after publication"), "{error}");

        let mut cleanup = checked_cleanup_for(&flow, &pool);
        cleanup.free_on_reassign.pop();
        let error = CleanupPlan::resolve(&flow, &cleanup, &pool)
            .err()
            .expect("edited cleanup must be rejected");
        assert!(error.contains("changed after publication"), "{error}");
    }

    #[test]
    fn cleanup_rejects_each_dense_table_length_mismatch() {
        let (flow, pool, ..) = sum_fixture();
        for table in 0..4 {
            let mut cleanup = checked_cleanup_for(&flow, &pool);
            match table {
                0 => cleanup.free_on_reassign.pop(),
                1 => cleanup.assign_binding.pop(),
                2 => cleanup.consumed_concat_lhs.pop(),
                3 => cleanup.field_free_on_reassign.pop(),
                _ => unreachable!(),
            };
            cleanup.seal();
            let error = CleanupPlan::resolve(&flow, &cleanup, &pool)
                .err()
                .expect("a resealed table with the wrong arena length must be rejected");
            assert!(
                error.contains("dense tables belong to a different value arena"),
                "table {table}: {error}"
            );
        }
    }

    fn int_parameter(pool: &mut InternPool) -> TirParam {
        TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("p"),
            pool.int(),
            ParamMode::Borrow,
            Span::EMPTY,
        )
    }

    #[test]
    fn declaration_with_parameter_initializer_resolves_without_drops() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let int = pool.int();
        let param = int_parameter(&mut pool);
        let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), int, false);
        let one = builder.int_const(1, int, Span::EMPTY);
        let decl = builder.var_decl(local, false, int, one, Span::EMPTY);
        let replacement = builder.var_decl(local, false, int, TirRef::param(0), Span::EMPTY);
        let tir = builder.finish(&[decl]);
        let flow = Flow::build(&tir, &pool);
        let transformed = flow
            .transform()
            .replace_value(
                ValueId::from_tir(decl),
                flow.values().inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect("a parameter initializer is availability-valid");
        let cleanup = checked_cleanup_for(&transformed, &pool);

        let plan = CleanupPlan::resolve(&transformed, &cleanup, &pool)
            .expect("parameter operands must not index the instruction arena");
        assert!(plan.releases.is_empty());
        assert!(plan.payloads.is_empty());
    }

    #[test]
    fn assignment_with_parameter_value_releases_displaced_generation_exactly() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let int = pool.int();
        let param = int_parameter(&mut pool);
        let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), int, true);
        let one = builder.int_const(1, int, Span::EMPTY);
        let decl = builder.var_decl(local, true, int, one, Span::EMPTY);
        let two = builder.int_const(2, int, Span::EMPTY);
        let assign = builder.assign(local, int, two, Span::EMPTY);
        let replacement = builder.assign(local, int, TirRef::param(0), Span::EMPTY);
        let tir = builder.finish(&[decl, assign]);
        let flow = Flow::build(&tir, &pool);
        let transformed = flow
            .transform()
            .replace_value(
                ValueId::from_tir(assign),
                flow.values().inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect("a parameter assignment is availability-valid");
        let mut cleanup = checked_cleanup_for(&transformed, &pool);
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterStep {
                inst: ValueId::from_tir(assign),
            },
            target: ValueId::from_tir(one),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let plan = CleanupPlan::resolve(&transformed, &cleanup, &pool)
            .expect("parameter operands must not index the instruction arena");
        let storages: Vec<_> = plan
            .releases_for(0)
            .map(|release| release.storage)
            .collect();
        assert_eq!(storages, [ReleaseStorage::Value(ValueId::from_tir(one))]);
    }

    fn direct_parameter_move_fixture()
    -> (Flow, InternPool, FunctionSidecar, PlaceId, PlaceId, ValueId) {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let param = TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("p"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        );
        let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, false);
        let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
        let decl = builder.var_decl(local, false, str_ty, first, Span::EMPTY);
        let replacement = builder.var_decl(local, false, str_ty, TirRef::param(0), Span::EMPTY);
        let tir = builder.finish(&[decl]);
        let flow = Flow::build(&tir, &pool);
        let local_home = flow.resolve(local).expect("local place");
        let transformed = flow
            .transform()
            .replace_value(
                ValueId::from_tir(decl),
                flow.values().inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect("direct parameter move must publish");
        let param_home = transformed
            .places
            .iter()
            .position(|place| matches!(place, crate::flow::Place::Param { index: 0, .. }))
            .map(|index| PlaceId(index as u32))
            .expect("parameter place");
        let cleanup = checked_cleanup_for(&transformed, &pool);
        (
            transformed,
            pool,
            cleanup,
            param_home,
            local_home,
            ValueId::from_tir(decl),
        )
    }

    #[test]
    fn original_parameter_release_before_direct_move_uses_parameter_home() {
        let (flow, pool, mut cleanup, param_home, _local_home, decl) =
            direct_parameter_move_fixture();
        cleanup.drops.push(DropOp {
            position: DropPosition::BeforeStep { inst: decl },
            target: ValueId::param(0),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let plan = CleanupPlan::resolve(&flow, &cleanup, &pool).expect("original release resolves");
        let storages: Vec<_> = plan
            .releases_for(0)
            .map(|release| release.storage)
            .collect();
        assert_eq!(storages, [ReleaseStorage::Binding(param_home)]);
    }

    #[test]
    fn original_parameter_release_rejects_unrelated_local_binding() {
        let (flow, pool, mut cleanup, _param_home, local_home, decl) =
            direct_parameter_move_fixture();
        cleanup.drops.push(DropOp {
            position: DropPosition::BeforeStep { inst: decl },
            target: ValueId::param(0),
            binding: Some(local_home),
            span: Span::EMPTY,
        });
        cleanup.seal();

        let error = match CleanupPlan::resolve(&flow, &cleanup, &pool) {
            Ok(_) => panic!("a parameter release must not alias an unrelated local"),
            Err(error) => error,
        };
        assert!(error.contains("does not belong"), "{error}");
    }

    #[test]
    fn original_parameter_release_without_direct_move_uses_parameter_home() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let param = TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("p"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        );
        let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, false);
        let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
        let decl = builder.var_decl(local, false, str_ty, first, Span::EMPTY);
        let tir = builder.finish(&[decl]);
        let flow = Flow::build(&tir, &pool);
        let param_home = flow
            .places
            .iter()
            .position(|place| matches!(place, crate::flow::Place::Param { index: 0, .. }))
            .map(|index| PlaceId(index as u32))
            .expect("parameter place");
        let mut cleanup = checked_cleanup_for(&flow, &pool);
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterStep {
                inst: ValueId::from_tir(decl),
            },
            target: ValueId::param(0),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let plan = CleanupPlan::resolve(&flow, &cleanup, &pool).expect("original release resolves");
        let storages: Vec<_> = plan
            .releases_for(0)
            .map(|release| release.storage)
            .collect();
        assert_eq!(storages, [ReleaseStorage::Binding(param_home)]);
    }

    #[test]
    fn local_release_rejects_unrelated_parameter_binding() {
        let (flow, pool, mut cleanup, param_home, _local_home, decl) =
            direct_parameter_move_fixture();
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterStep { inst: decl },
            target: decl,
            binding: Some(param_home),
            span: Span::EMPTY,
        });
        cleanup.seal();

        let error = CleanupPlan::resolve(&flow, &cleanup, &pool)
            .err()
            .expect("a local release must not alias an unrelated parameter");
        assert!(error.contains("does not belong"), "{error}");
    }

    #[test]
    fn explicit_binding_intent_distinguishes_current_home_from_displaced_producer() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, true);
        let first = builder.str_const(pool.intern_str("first"), str_ty, Span::EMPTY);
        let decl = builder.var_decl(local, true, str_ty, first, Span::EMPTY);
        let second = builder.str_const(pool.intern_str("second"), str_ty, Span::EMPTY);
        let assign = builder.assign(local, str_ty, second, Span::EMPTY);
        let tir = builder.finish(&[decl, assign]);
        let flow = Flow::build(&tir, &pool);
        let home = flow.resolve(local).expect("local home");
        let decl = ValueId::from_tir(decl);
        let first = ValueId::from_tir(first);
        let assign = ValueId::from_tir(assign);
        let mut cleanup = checked_cleanup_for(&flow, &pool);
        cleanup.drops.extend([
            DropOp {
                position: DropPosition::BeforeStep { inst: assign },
                target: decl,
                binding: Some(home),
                span: Span::EMPTY,
            },
            DropOp {
                position: DropPosition::AfterStep { inst: assign },
                target: first,
                binding: None,
                span: Span::EMPTY,
            },
            DropOp {
                position: DropPosition::AfterStep { inst: assign },
                target: decl,
                binding: Some(home),
                span: Span::EMPTY,
            },
        ]);
        cleanup.seal();

        let plan = CleanupPlan::resolve(&flow, &cleanup, &pool).expect("release intent resolves");
        let storages = |drop| {
            plan.releases_for(drop)
                .map(|release| release.storage)
                .collect::<Vec<_>>()
        };
        assert_eq!(storages(0), [ReleaseStorage::Binding(home)]);
        assert_eq!(storages(1), [ReleaseStorage::Value(first)]);
        assert_eq!(storages(2), [ReleaseStorage::Binding(home)]);
    }

    #[test]
    fn after_edge_with_out_of_range_source_returns_error() {
        let (flow, pool, mut cleanup, _param_home, _local_home, _decl) =
            direct_parameter_move_fixture();
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterEdge {
                from: crate::flow::BlockId(u32::MAX),
                to: flow.entry,
            },
            target: ValueId::param(0),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let error = match CleanupPlan::resolve(&flow, &cleanup, &pool) {
            Ok(_) => panic!("an out-of-range edge source must not resolve"),
            Err(error) => error,
        };
        assert!(error.contains("unresolved cleanup position"), "{error}");
    }

    #[test]
    fn noncanonical_join_schedule_is_rejected_without_panicking() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let bool_ty = pool.bool_();
        let params = vec![
            TirParam::new(
                BindingId::from_index(0),
                pool.intern_str("p"),
                str_ty,
                ParamMode::Move,
                Span::EMPTY,
            ),
            TirParam::new(
                BindingId::from_index(1),
                pool.intern_str("outer"),
                bool_ty,
                ParamMode::Borrow,
                Span::EMPTY,
            ),
            TirParam::new(
                BindingId::from_index(2),
                pool.intern_str("inner"),
                bool_ty,
                ParamMode::Borrow,
                Span::EMPTY,
            ),
        ];
        let mut builder = TirBuilder::new(main, params, pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, true);
        let initial = builder.str_const(pool.intern_str("initial"), str_ty, Span::EMPTY);
        let decl = builder.var_decl(local, true, str_ty, initial, Span::EMPTY);
        let replacement_value =
            builder.str_const(pool.intern_str("replacement"), str_ty, Span::EMPTY);
        let assign = builder.assign(local, str_ty, replacement_value, Span::EMPTY);
        let replacement = builder.assign(local, str_ty, TirRef::param(0), Span::EMPTY);
        let inner_condition = builder.var(BindingId::from_index(2), bool_ty, Span::EMPTY);
        let inner_if = builder.if_stmt(
            inner_condition,
            &[assign],
            &[],
            None,
            pool.void(),
            Span::EMPTY,
        );
        let marker = builder.str_const(pool.intern_str("marker"), str_ty, Span::EMPTY);
        let marker_stmt = builder.unary(TirTag::ExprStmt, pool.void(), marker, Span::EMPTY);
        let outer_condition = builder.var(BindingId::from_index(1), bool_ty, Span::EMPTY);
        let outer_if = builder.if_stmt(
            outer_condition,
            &[inner_if, marker_stmt],
            &[],
            None,
            pool.void(),
            Span::EMPTY,
        );
        let tir = builder.finish(&[decl, outer_if]);
        let flow = Flow::build(&tir, &pool);
        let transformed = flow
            .transform()
            .replace_value(
                ValueId::from_tir(assign),
                flow.values().inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect("nested direct parameter move must publish");
        let param_home = transformed
            .places
            .iter()
            .position(|place| matches!(place, crate::flow::Place::Param { index: 0, .. }))
            .map(|index| PlaceId(index as u32))
            .expect("parameter home");
        let mut cleanup = checked_cleanup_for(&transformed, &pool);
        cleanup.transfers.push(crate::ownership::StorageTransfer {
            source: param_home,
            target: ValueId::param(0),
            site: ValueId::from_tir(assign),
        });
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterStep {
                inst: ValueId::from_tir(outer_if),
            },
            target: ValueId::param(0),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let error = CleanupPlan::resolve(&transformed, &cleanup, &pool)
            .err()
            .expect("mixed parameter storage at the later join must be rejected");
        assert!(error.contains("noncanonical cleanup choices"), "{error}");
    }

    #[test]
    fn explicit_after_edge_from_empty_block_does_not_relocate_to_other_successor() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let param = TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("p"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        );
        let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
        let local =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, true);
        let initial = builder.str_const(pool.intern_str("initial"), str_ty, Span::EMPTY);
        let decl = builder.var_decl(local, true, str_ty, initial, Span::EMPTY);
        let replacement_value =
            builder.str_const(pool.intern_str("replacement"), str_ty, Span::EMPTY);
        let assign = builder.assign(local, str_ty, replacement_value, Span::EMPTY);
        let replacement = builder.assign(local, str_ty, TirRef::param(0), Span::EMPTY);
        let int_ty = pool.int();
        let start = builder.int_const(0, int_ty, Span::EMPTY);
        let end = builder.int_const(3, int_ty, Span::EMPTY);
        let induction =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("i"), int_ty, false);
        let loop_inst =
            builder.for_range(induction, start, end, &[assign], pool.void(), Span::EMPTY);
        let tir = builder.finish(&[decl, loop_inst]);
        let flow = Flow::build(&tir, &pool);
        let transformed = flow
            .transform()
            .replace_value(
                ValueId::from_tir(assign),
                flow.values().inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect("loop-carried direct parameter move must publish");
        let param_home = transformed
            .places
            .iter()
            .position(|place| matches!(place, crate::flow::Place::Param { index: 0, .. }))
            .map(|index| PlaceId(index as u32))
            .expect("parameter home");
        let mut cleanup = checked_cleanup_for(&transformed, &pool);
        cleanup.transfers.push(crate::ownership::StorageTransfer {
            source: param_home,
            target: ValueId::param(0),
            site: ValueId::from_tir(assign),
        });
        let from = match transformed.term(transformed.entry) {
            crate::flow::Terminator::For { header, .. } => *header,
            other => panic!("entry must enter the for header: {other:?}"),
        };
        assert!(transformed.block_steps(from).is_empty());
        assert_eq!(transformed.predecessors(from).len(), 2);
        assert_eq!(transformed.successors(from).len(), 2);
        let to = transformed.successors(from)[0];
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterEdge { from, to },
            target: ValueId::param(0),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let error = CleanupPlan::resolve(&transformed, &cleanup, &pool)
            .err()
            .expect("mixed storage on the explicit edge must be rejected");
        assert!(error.contains("noncanonical cleanup choices"), "{error}");
        assert!(
            error.contains(&format!("FirePoint {{ block: {from:?}, ordinal: 0 }}")),
            "the error must remain on the requested edge: {error}"
        );
        assert_ne!(to, transformed.successors(from)[1]);
    }

    #[test]
    fn parameter_match_scrutinee_is_rejected_during_publication() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let field = pool.intern_str("text");
        let pair = pool.anon_struct(&[(field, pool.str_())]);
        let param = TirParam::new(
            BindingId::from_index(0),
            pool.intern_str("p"),
            pair,
            ParamMode::Move,
            Span::EMPTY,
        );
        let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
        let text = builder.str_const(pool.intern_str("heap"), pool.str_(), Span::EMPTY);
        let aggregate = builder.struct_lit(pair, &[(0, text)], Span::EMPTY);
        let arm = crate::tir::TypedMatchArm {
            span: Span::EMPTY,
            discriminant: crate::tir::Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: crate::tir::TypedMatchBody::Stmts(&[]),
        };
        let matched = builder.match_expr(aggregate, pool.void(), &[arm], Span::EMPTY);
        let replacement = builder.match_expr(TirRef::param(0), pool.void(), &[arm], Span::EMPTY);
        let tir = builder.finish(&[matched]);
        let flow = Flow::build(&tir, &pool);

        let error = flow
            .transform()
            .replace_value(
                ValueId::from_tir(matched),
                flow.values().inst(ValueId::from_tir(replacement)).data,
            )
            .finish(&pool)
            .expect_err("a parameter match scrutinee must fail checked publication");
        assert_eq!(error, "malformed Match payload");
    }
}

#[cfg(test)]
mod payload_tests {
    use super::*;
    use crate::flow::{BlockId, DropOp, Terminator};
    use crate::span::Span;
    use crate::tir::{ParamMode, TirBuilder};

    fn checked_cleanup_for(flow: &Flow, pool: &InternPool) -> FunctionSidecar {
        let mut cleanup = FunctionSidecar::for_analysis(flow, pool).expect("analysis cleanup");
        cleanup.seal();
        cleanup
    }

    #[test]
    fn arm_start_payload_release_survives_transferred_scrutinee_seat() {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let pair_name = pool.intern_str("Pair");
        let both = pool.intern_str("Both");
        let pair = pool.declare_enum(crate::declaration::DeclId::synthetic(0), pair_name);
        let first_name = pool.intern_str("first");
        let second_name = pool.intern_str("second");
        pool.define_enum(
            pair,
            pair_name,
            &[crate::types::EnumVariantDef {
                name: both,
                kind: crate::types::VariantKind::Tuple,
                fields: vec![(first_name, str_ty), (second_name, str_ty)],
            }],
            crate::types::StructFlags::default(),
        );
        let mut builder = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
        let _p =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("p"), pair, false);
        let x =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, false);
        let first = builder.str_const(pool.intern_str("first heap payload"), str_ty, Span::EMPTY);
        let second = builder.str_const(pool.intern_str("second heap payload"), str_ty, Span::EMPTY);
        let scrutinee = builder.enum_lit(pair, 0, false, &[(0, first), (1, second)], Span::EMPTY);
        let x_read = builder.var(x, str_ty, Span::EMPTY);
        let print = builder.call(
            crate::declaration::DeclId::NONE,
            pool.intern_str("print"),
            &[x_read],
            &[ParamMode::Borrow],
            pool.void(),
            Span::EMPTY,
        );
        builder.field_access(scrutinee, 0, str_ty, Span::EMPTY);
        let match_inst = builder.match_expr(
            scrutinee,
            pool.void(),
            &[crate::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: crate::tir::Discriminant::Variant(0),
                bindings: &[crate::tir::MatchBinding {
                    field_index: 0,
                    id: x,
                    ty: str_ty,
                }],
                guards: &[],
                body: crate::tir::TypedMatchBody::Stmts(&[print]),
            }],
            Span::EMPTY,
        );
        let tir = builder.with_layout_context(&pool).finish(&[match_inst]);
        let flow = Flow::build(&tir, &pool);
        let arm = flow
            .terms
            .iter()
            .find_map(|term| match *term {
                Terminator::Switch { arms, .. } => arms
                    .as_range()
                    .next()
                    .map(|index| BlockId(flow.extra[index])),
                _ => None,
            })
            .expect("match arm block");
        let mut cleanup = checked_cleanup_for(&flow, &pool);
        cleanup.drops.push(DropOp {
            position: DropPosition::BlockStart { block: arm },
            target: scrutinee.into(),
            binding: None,
            span: Span::EMPTY,
        });
        cleanup.seal();

        let plan =
            CleanupPlan::resolve(&flow, &cleanup, &pool).expect("payload cleanup must resolve");
        let releases: Vec<_> = plan.releases_for(0).collect();
        assert_eq!(
            releases.len(),
            1,
            "the unbound needs-drop field must retain its arm-start release: {:?}",
            plan.releases
        );
        assert_eq!(releases[0].storage, ReleaseStorage::Value(scrutinee.into()));
        let payload = plan.payloads[0].as_ref().expect("payload field release");
        assert_eq!(payload.match_inst, ValueId::from_tir(match_inst));
        assert_eq!(
            payload.fields.len(),
            1,
            "only the wildcard field is unbound"
        );
        assert_eq!(payload.fields[0].ty, str_ty);
    }
}
