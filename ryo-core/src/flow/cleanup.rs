//! Resolve cleanup storage before machine-code emission.

use super::{
    DropPosition, Flow, PlaceId, ValueId, ValueTable, WriteKind,
    fire_points::{FirePoints, FireVerdict},
};
use crate::ownership::FunctionSidecar;
use crate::tir::TirTag;
use crate::types::{InternPool, TypeId};
use std::collections::{HashMap, HashSet};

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
pub struct CleanupPlan {
    pub releases: Vec<ReleaseStorage>,
    pub payloads: Vec<Option<PayloadRelease>>,
}

impl CleanupPlan {
    pub fn resolve(
        flow: &Flow,
        cleanup: &FunctionSidecar,
        pool: &InternPool,
    ) -> Result<Self, String> {
        // Callers enforce artifact association at their phase boundary. This
        // resolver also serves validators that deliberately corrupt raw schedules.
        let mut homes = HashMap::new();
        let mut parameter_destinations = HashSet::new();
        let mut last = vec![None; flow.places.len()];
        for step in &flow.steps {
            let Some(write) = step.facts.write else {
                continue;
            };
            let value = match (flow.values().inst(step.inst).tag, write.kind) {
                (TirTag::VarDecl, WriteKind::Init) => {
                    homes.insert(step.inst, write.place);
                    flow.values().var_decl_view(step.inst).initializer
                }
                (TirTag::Assign, WriteKind::Replace) => flow.values().assign_view(step.inst).value,
                _ => continue,
            };
            let parameter_sourced = value.is_param()
                || flow.step_of(value).is_some_and(|step| {
                    step.facts.read.is_some_and(|place| {
                        matches!(flow.place(place), super::Place::Param { .. })
                    })
                });
            if parameter_sourced {
                parameter_destinations.insert(write.place);
            }
            homes.insert(value, write.place);
            last[write.place.0 as usize] = Some(value);
        }
        for (index, place) in flow.places.iter().enumerate() {
            if let super::Place::Token { inst, .. } = place {
                homes.insert(*inst, PlaceId(index as u32));
                last[index] = Some(*inst);
            }
        }
        let targets: HashSet<_> = cleanup.drops.iter().map(|drop| drop.target).collect();
        let points = FirePoints::new(flow);
        let mut releases = Vec::with_capacity(cleanup.drops.len());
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
        for drop in &cleanup.drops {
            let payload = if let DropPosition::BlockStart { block } = drop.position {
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
            } else {
                None
            };
            payloads.push(payload);
            if matches!(points.resolve(drop.position), FireVerdict::Unresolved) {
                return Err(format!("unresolved cleanup position {:?}", drop.position));
            }
            let home = if let Some(index) = drop.target.as_param_index() {
                flow.places
                    .iter()
                    .position(|p| matches!(p, super::Place::Param { index: n, .. } if *n == index))
                    .map(|index| PlaceId(index as u32))
            } else {
                flow.local_of_decl(drop.target)
                    .filter(|home| parameter_destinations.contains(home))
                    .or_else(|| homes.get(&drop.target).copied())
            };
            if let Some(binding) = drop.binding {
                if home != Some(binding) {
                    return Err(format!(
                        "release target {:?} does not belong to {binding:?}",
                        drop.target
                    ));
                }
                releases.push(ReleaseStorage::Binding(binding));
                continue;
            }
            let binding = home.filter(|place| {
                matches!(drop.position, DropPosition::BlockStart { .. })
                    || drop.target.is_param()
                    || flow.local_of_decl(drop.target).is_some_and(|home| {
                        home == *place && parameter_destinations.contains(&home)
                    })
                    || last[place.0 as usize]
                        .is_some_and(|value| value == drop.target || !targets.contains(&value))
            });
            releases.push(
                binding
                    .map(ReleaseStorage::Binding)
                    .unwrap_or(ReleaseStorage::Value(drop.target)),
            );
        }
        for release in &cleanup.promotion_frees {
            if matches!(points.resolve(release.position), FireVerdict::Unresolved) {
                return Err(format!(
                    "unresolved promotion position {:?}",
                    release.position
                ));
            }
        }
        Ok(Self { releases, payloads })
    }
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
    fn assignment_with_parameter_value_preserves_last_write_storage() {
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
        let home = flow.resolve(local).expect("local place");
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
        assert_eq!(plan.releases, [ReleaseStorage::Binding(home)]);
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
        assert_eq!(plan.releases, [ReleaseStorage::Binding(param_home)]);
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
        assert_eq!(plan.releases, [ReleaseStorage::Binding(param_home)]);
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
