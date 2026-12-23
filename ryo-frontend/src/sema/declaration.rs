use super::error_inference::InferenceState;
use ryo_core::declaration::DeclId;
use ryo_core::tir::Tir;
use ryo_core::types::TypeId;
use std::collections::HashMap;

/// Resolution status for one declaration's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeclState {
    Unresolved,
    InProgress,
    Resolved,
    /// Callers recover through the error sentinel without cascading.
    Failed,
}

#[derive(Clone)]
pub(super) struct FunctionSig {
    pub(super) params: Vec<TypeId>,
    pub(super) param_modes: Vec<ryo_core::tir::ParamMode>,
    pub(super) return_type: TypeId,
}

pub(super) struct DeclarationUnit {
    decl: DeclId,
    body: u32,
    name: ryo_core::types::StringId,
    span: ryo_core::uir::Span,
    signature: Option<FunctionSig>,
    state: DeclState,
    inference: Option<InferenceState>,
    result: Option<Tir>,
}

pub(super) struct DeclarationUnits {
    units: Vec<DeclarationUnit>,
    by_decl: HashMap<DeclId, usize>,
}

impl DeclarationUnits {
    pub(super) fn new(
        functions: &[DeclId],
        bodies: &[ryo_core::uir::FuncBody],
    ) -> Result<Self, usize> {
        assert_eq!(
            functions.len(),
            bodies.len(),
            "declaration IDs and bodies must have the same length"
        );
        let mut units = Vec::with_capacity(functions.len());
        let mut by_decl = HashMap::with_capacity(functions.len());
        for (index, &decl) in functions.iter().enumerate() {
            if by_decl.insert(decl, index).is_some() {
                return Err(index);
            }
            let metadata = &bodies[index];
            units.push(DeclarationUnit {
                decl,
                body: u32::try_from(index).expect("UIR body index out of range"),
                name: metadata.name,
                span: metadata.span,
                signature: None,
                state: DeclState::Unresolved,
                inference: None,
                result: None,
            });
        }
        Ok(Self { units, by_decl })
    }

    pub(super) fn len(&self) -> usize {
        self.units.len()
    }

    pub(super) fn get(&self, decl: DeclId) -> &DeclarationUnit {
        &self.units[self.by_decl[&decl]]
    }

    pub(super) fn get_mut(&mut self, decl: DeclId) -> &mut DeclarationUnit {
        &mut self.units[self.by_decl[&decl]]
    }

    pub(super) fn at_body(&self, body: usize) -> &DeclarationUnit {
        &self.units[body]
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, DeclarationUnit> {
        self.units.iter()
    }

    pub(super) fn iter_mut(&mut self) -> std::slice::IterMut<'_, DeclarationUnit> {
        self.units.iter_mut()
    }

    pub(super) fn into_results(self) -> Vec<Tir> {
        self.units
            .into_iter()
            .filter_map(|unit| unit.result)
            .collect()
    }
}

impl DeclarationUnit {
    pub(super) fn decl(&self) -> DeclId {
        self.decl
    }

    pub(super) fn body(&self) -> u32 {
        self.body
    }

    pub(super) fn name(&self) -> ryo_core::types::StringId {
        self.name
    }

    pub(super) fn span(&self) -> ryo_core::uir::Span {
        self.span
    }

    pub(super) fn install_signature(&mut self, signature: FunctionSig) {
        assert!(self.signature.is_none(), "signature already installed");
        self.signature = Some(signature);
    }

    pub(super) fn signature(&self) -> &FunctionSig {
        self.signature
            .as_ref()
            .expect("signature must be resolved before use")
    }

    pub(super) fn signature_mut(&mut self) -> &mut FunctionSig {
        self.signature
            .as_mut()
            .expect("signature must be resolved before use")
    }

    pub(super) fn state(&self) -> DeclState {
        self.state
    }

    pub(super) fn begin_body(&mut self) -> bool {
        if self.state != DeclState::Unresolved {
            return false;
        }
        assert!(
            self.signature.is_some(),
            "body analysis requires a resolved signature"
        );
        self.state = DeclState::InProgress;
        true
    }

    pub(super) fn mark_failed(&mut self) {
        assert_ne!(
            self.state,
            DeclState::Resolved,
            "resolved declaration cannot fail"
        );
        self.state = DeclState::Failed;
        self.result = None;
    }

    pub(super) fn store_result(&mut self, tir: Tir) {
        assert_eq!(self.state, DeclState::InProgress);
        assert!(self.result.is_none(), "body result already stored");
        self.result = Some(tir);
    }

    pub(super) fn mark_resolved(&mut self) {
        assert_eq!(self.state, DeclState::InProgress);
        assert!(self.result().is_some(), "resolved body requires TIR");
        self.state = DeclState::Resolved;
    }

    pub(super) fn result(&self) -> Option<&Tir> {
        self.result.as_ref()
    }

    pub(super) fn result_mut(&mut self) -> &mut Tir {
        self.result.as_mut().expect("body result must be stored")
    }

    pub(super) fn initialize_inference(&mut self) {
        self.inference.get_or_insert_with(Default::default);
    }

    pub(super) fn inference(&self) -> Option<&InferenceState> {
        self.inference.as_ref()
    }

    pub(super) fn inference_mut(&mut self) -> &mut InferenceState {
        self.inference
            .as_mut()
            .expect("inference state must be initialized")
    }
}

#[cfg(test)]
mod tests {
    use super::{DeclState, DeclarationUnit, DeclarationUnits, FunctionSig};
    use ryo_core::declaration::DeclId;
    use ryo_core::tir::{Tir, TirBuilder};
    use ryo_core::types::InternPool;
    use ryo_core::uir::Span;

    fn try_units(ids: &[DeclId]) -> Result<DeclarationUnits, usize> {
        let mut pool = InternPool::new();
        let mut builder = ryo_core::uir::UirBuilder::new();
        for index in 0..ids.len() {
            let name = pool.intern_str(&format!("f{index}"));
            builder.add_function(name, vec![], None, &[], Span::EMPTY);
        }
        let uir = builder.finish();
        DeclarationUnits::new(ids, &uir.func_bodies)
    }

    fn signature(pool: &InternPool) -> FunctionSig {
        FunctionSig {
            params: vec![],
            param_modes: vec![],
            return_type: pool.void(),
        }
    }

    fn tir(pool: &mut InternPool, decl: DeclId, name: &str) -> Tir {
        let name = pool.intern_str(name);
        TirBuilder::new(name, vec![], pool.void(), Span::EMPTY)
            .with_decl(decl)
            .finish(&[])
    }

    fn resolve(unit: &mut DeclarationUnit, pool: &InternPool, result: Tir) {
        unit.install_signature(signature(pool));
        assert!(unit.begin_body());
        unit.store_result(result);
        unit.mark_resolved();
    }

    #[test]
    fn units_are_decl_keyed_and_source_ordered() {
        let ids = [DeclId::synthetic(7), DeclId::synthetic(3)];
        let units = try_units(&ids).unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units.get(ids[0]).body(), 0);
        assert_eq!(units.get(ids[1]).body(), 1);
        assert_eq!(
            units.iter().map(|unit| unit.decl()).collect::<Vec<_>>(),
            ids
        );
        assert!(units.iter().all(|unit| unit.inference().is_none()));
    }

    #[test]
    fn units_retain_declaration_names_and_spans() {
        let mut pool = InternPool::new();
        let first_name = pool.intern_str("first");
        let second_name = pool.intern_str("second");
        let mut builder = ryo_core::uir::UirBuilder::new();
        builder.add_function(first_name, vec![], None, &[], Span::new(10, 20));
        builder.add_function(second_name, vec![], None, &[], Span::new(30, 40));
        let uir = builder.finish();
        let ids = [DeclId::synthetic(7), DeclId::synthetic(3)];
        let units = DeclarationUnits::new(&ids, &uir.func_bodies).unwrap();

        assert_eq!(units.get(ids[0]).name(), first_name);
        assert_eq!(units.get(ids[0]).span(), Span::new(10, 20));
        assert_eq!(units.get(ids[1]).name(), second_name);
        assert_eq!(units.get(ids[1]).span(), Span::new(30, 40));
    }

    #[test]
    fn duplicate_decl_ids_are_rejected() {
        let id = DeclId::synthetic(7);
        assert_eq!(try_units(&[id, id]).err(), Some(1));
    }

    #[test]
    fn body_success_and_failure_transitions_own_results() {
        let ids = [DeclId::synthetic(7), DeclId::synthetic(3)];
        let mut pool = InternPool::new();
        let first_tir = tir(&mut pool, ids[0], "first");
        let second_tir = tir(&mut pool, ids[1], "second");
        let mut units = try_units(&ids).unwrap();

        resolve(units.get_mut(ids[0]), &pool, first_tir);
        assert_eq!(units.get(ids[0]).state(), DeclState::Resolved);
        assert!(units.get(ids[0]).result().is_some());
        assert!(!units.get_mut(ids[0]).begin_body());

        let second = units.get_mut(ids[1]);
        second.install_signature(signature(&pool));
        assert!(second.begin_body());
        second.store_result(second_tir);
        second.mark_failed();
        assert_eq!(second.state(), DeclState::Failed);
        assert!(second.result().is_none());
        assert!(!second.begin_body());
    }

    #[test]
    #[should_panic]
    fn resolved_units_cannot_complete_twice() {
        let id = DeclId::synthetic(7);
        let mut pool = InternPool::new();
        let result = tir(&mut pool, id, "main");
        let mut units = try_units(&[id]).unwrap();
        resolve(units.get_mut(id), &pool, result);
        units.get_mut(id).mark_resolved();
    }

    #[test]
    fn units_publish_results_in_source_order() {
        let ids = [DeclId::synthetic(7), DeclId::synthetic(3)];
        let mut pool = InternPool::new();
        let first_tir = tir(&mut pool, ids[0], "first");
        let second_tir = tir(&mut pool, ids[1], "second");
        let mut units = try_units(&ids).unwrap();
        resolve(units.get_mut(ids[0]), &pool, first_tir);
        resolve(units.get_mut(ids[1]), &pool, second_tir);

        let names = units
            .into_results()
            .iter()
            .map(|tir| tir.name)
            .map(|name| pool.str(name))
            .collect::<Vec<_>>();
        assert_eq!(names, ["first", "second"]);
    }
}
