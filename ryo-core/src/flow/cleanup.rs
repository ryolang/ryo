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
            payloads.push(payload_release(flow, pool, &payload_arms, drop));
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
                    )?;
                }
                FireVerdict::ResolvedPerArm(points) => {
                    for point in points {
                        let position = DropPosition::BlockStart { block: point.block };
                        plan_point(flow, &analysis, index, drop, point, position, &mut releases)?;
                    }
                }
                FireVerdict::Unresolved => {
                    return Err(format!("unresolved cleanup position {:?}", drop.position));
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

fn plan_point(
    flow: &Flow,
    analysis: &super::seats::SeatAnalysis,
    index: usize,
    drop: &super::DropOp,
    point: FirePoint,
    position: DropPosition,
    releases: &mut Vec<PlannedRelease>,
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
        );
    }

    for predecessor in flow.predecessors(point.block) {
        let edge = FirePoint {
            block: *predecessor,
            ordinal: flow.block_steps(*predecessor).len() as u32,
        };
        let edge_options = analysis.storage_options_at(edge, drop)?;
        if edge_options.len() != 1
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
            DropPosition::PreTerminator {
                block: *predecessor,
            },
            edge_options,
            releases,
        )?;
    }
    Ok(())
}

fn push_options(
    values: &ValueTable,
    index: usize,
    drop: &super::DropOp,
    point: FirePoint,
    position: DropPosition,
    options: Vec<Option<ReleaseStorage>>,
    releases: &mut Vec<PlannedRelease>,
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
    if let Some(Some(storage)) = options.first() {
        releases.push(PlannedRelease {
            drop: index,
            position,
            point,
            storage: *storage,
        });
    }
    Ok(())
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
    use crate::tir::{BindingId, ParamMode, TirBuilder, TirParam, TirRef};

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
        let cleanup = FunctionSidecar::new(main, tir.instructions.len());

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
        let mut cleanup = FunctionSidecar::new(main, tir.instructions.len());
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterStep {
                inst: ValueId::from_tir(assign),
            },
            target: ValueId::from_tir(one),
            binding: None,
            span: Span::EMPTY,
        });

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
        let cleanup = FunctionSidecar::new(main, tir.instructions.len());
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
        let mut cleanup = FunctionSidecar::new(main, tir.instructions.len());
        cleanup.drops.push(DropOp {
            position: DropPosition::AfterStep {
                inst: ValueId::from_tir(decl),
            },
            target: ValueId::param(0),
            binding: None,
            span: Span::EMPTY,
        });

        let plan = CleanupPlan::resolve(&flow, &cleanup, &pool).expect("original release resolves");
        let storages: Vec<_> = plan
            .releases_for(0)
            .map(|release| release.storage)
            .collect();
        assert_eq!(storages, [ReleaseStorage::Binding(param_home)]);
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
