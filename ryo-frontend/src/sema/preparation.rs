use super::{DeclState, Sema, SemaReport, error_inference, resolution, scheduler};
use ryo_core::declaration::DeclId;
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::tir::Tir;
use ryo_core::types::StringId;
use ryo_core::uir::Span;

pub(super) struct PreparedSema<'a> {
    sema: Sema<'a>,
    body_map: ryo_core::uir::UirBodyMap,
    driven: bool,
}

impl<'a> Sema<'a> {
    pub(super) fn prepare(mut self) -> Option<PreparedSema<'a>> {
        if self.body_map.is_none() || self.units.is_none() {
            return None;
        }
        if !resolution::declare_and_define(&mut self) {
            return None;
        }
        self.resolve_signatures();
        let body_map = self
            .body_map
            .take()
            .expect("validated Sema must have a body map");
        Some(PreparedSema {
            sema: self,
            body_map,
            driven: false,
        })
    }
}

impl<'a> std::ops::Deref for PreparedSema<'a> {
    type Target = Sema<'a>;

    fn deref(&self) -> &Self::Target {
        &self.sema
    }
}

impl<'a> std::ops::DerefMut for PreparedSema<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sema
    }
}

impl PreparedSema<'_> {
    pub(super) fn body_map(&self) -> &ryo_core::uir::UirBodyMap {
        &self.body_map
    }

    pub(super) fn drive(&mut self) {
        assert!(!self.driven, "Sema bodies can only be driven once");
        let has_inferred = self
            .units()
            .iter()
            .any(|unit| error_inference::is_inferred(self, unit.decl()));
        if !has_inferred {
            for index in 0..self.units().len() {
                let decl = self.units().at_body(index).decl();
                self.resolve_decl(decl);
            }
            self.driven = true;
            return;
        }

        for unit in self.units_mut().iter_mut() {
            unit.initialize_inference();
        }
        let graph = error_inference::direct_named_call_graph(self);
        error_inference::reject_recursive_inferred_components(self, &graph);
        let dependencies = error_inference::inferred_dependencies(self, &graph);
        let failed: Vec<bool> = self
            .units()
            .iter()
            .map(|unit| unit.state() == DeclState::Failed)
            .collect();
        let mut scheduler = scheduler::DeclarationScheduler::new(&dependencies, &failed);
        while let Some(body) = scheduler.next() {
            let decl = self.units().at_body(body as usize).decl();
            self.resolve_decl(decl);
            scheduler.complete(body);
        }

        for index in 0..self.units().len() {
            let decl = self.units().at_body(index).decl();
            if self.units().get(decl).state() == DeclState::Unresolved {
                let span = self.sema.uir.func_bodies[index].span;
                let message = format!(
                    "declaration scheduler stalled before analyzing '{}'",
                    self.sema.pool.str(self.sema.uir.func_bodies[index].name)
                );
                self.sema
                    .sink
                    .emit(Diag::error(span, DiagCode::InternalError, message));
                self.units_mut().get_mut(decl).mark_failed();
            }
        }
        self.driven = true;
    }

    pub(super) fn finish(mut self) -> SemaReport {
        assert!(self.driven, "Sema bodies must be driven before publication");
        let inferred = self.inferred_signatures();
        let warnings = std::mem::take(&mut self.sema.warnings);
        SemaReport {
            tirs: self.collect_results(),
            warnings,
            inferred,
        }
    }

    fn inferred_signatures(&self) -> Vec<super::InferredSignature> {
        self.units()
            .iter()
            .filter_map(|unit| {
                unit.inference()
                    .and_then(|state| state.final_union)
                    .map(|return_type| super::InferredSignature {
                        name: self.uir.func_bodies[unit.body() as usize].name,
                        return_type,
                    })
            })
            .collect()
    }

    fn collect_results(self) -> Vec<Tir> {
        self.sema
            .units
            .expect("validated Sema must have declaration units")
            .into_results()
    }

    #[allow(dead_code)]
    pub(super) fn require_decl(&mut self, callee: DeclId, span: Span, name: StringId) -> bool {
        match self.units().get(callee).state() {
            DeclState::Unresolved | DeclState::Resolved => true,
            DeclState::Failed => true,
            DeclState::InProgress => {
                let message = format!(
                    "cyclic dependency while resolving '{}'",
                    self.sema.pool.str(name)
                );
                self.sema
                    .sink
                    .emit(Diag::error(span, DiagCode::CycleInResolution, message));
                false
            }
        }
    }

    pub(super) fn resolve_decl(&mut self, decl: DeclId) {
        let body_index = self.sema.body_index(decl);
        let body = self
            .body_map
            .body(self.sema.uir, body_index)
            .expect("validated Sema body must have a checked view");
        if !self.sema.units_mut().get_mut(decl).begin_body() {
            return;
        }
        #[cfg(test)]
        super::TEST_ACTIVE_BODY.with(|active| {
            assert_eq!(
                active.get(),
                None,
                "body analysis entered a second declaration"
            );
            active.set(Some(decl));
        });

        let signature = self.sema.units().get(decl).signature().clone();
        let tir = super::analyze_function(&mut self.sema, decl, body, &signature);

        if self.sema.units().get(decl).state() != DeclState::Failed {
            self.sema.units_mut().get_mut(decl).store_result(tir);
            if error_inference::is_inferred(&self.sema, decl) {
                error_inference::finalize_inferred_function(&mut self.sema, decl);
            }
        }
        if self.sema.units().get(decl).state() == DeclState::Failed {
            self.sema.units_mut().get_mut(decl).mark_failed();
        } else {
            self.sema.units_mut().get_mut(decl).mark_resolved();
        }
        #[cfg(test)]
        super::TEST_ACTIVE_BODY.with(|active| active.set(None));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::lower;
    use super::super::{DeclState, Sema};
    use ryo_core::compilation::CompilationContext;
    use ryo_core::diag::{DiagCode, DiagSink};
    use std::path::Path;

    #[test]
    fn prepare_resolves_signatures_without_driving_bodies() {
        let src = "fn answer() -> int:\n\treturn 1\n\nfn main():\n\tprint(answer())\n";
        let (uir, mut pool, astgen_diags) = lower(src);
        assert!(astgen_diags.is_empty());
        let mut sink = DiagSink::new();
        let mut context = CompilationContext::new();
        let sema = Sema::new(
            &uir,
            &mut pool,
            &mut sink,
            src,
            Path::new("<test>"),
            &mut context,
        );
        let answer = sema.declaration_ids.functions[0];
        assert_eq!(sema.units().get(answer).state(), DeclState::Unresolved);
        assert!(sema.units().get(answer).result().is_none());

        let mut sema = sema.prepare().expect("preparation must succeed");
        assert_eq!(
            sema.units().get(answer).signature().return_type,
            sema.pool.int()
        );
        assert!(sema.units().get(answer).result().is_none());
        sema.drive();
        assert_eq!(sema.units().get(answer).state(), DeclState::Resolved);
        let report = sema.finish();
        let names = report
            .tirs
            .iter()
            .map(|tir| tir.name)
            .map(|name| pool.str(name))
            .collect::<Vec<_>>();
        assert_eq!(names, ["answer", "main"]);
    }

    #[test]
    fn prepare_preserves_parameter_modes() {
        let src = "fn update(inout value: int, move delta: int, scale: int):\n\tvalue += delta\n";
        let (uir, mut pool, astgen_diags) = lower(src);
        assert!(astgen_diags.is_empty());
        let mut sink = DiagSink::new();
        let mut context = CompilationContext::new();
        let sema = Sema::new(
            &uir,
            &mut pool,
            &mut sink,
            src,
            Path::new("<test>"),
            &mut context,
        );
        let update = sema.declaration_ids.functions[0];

        let sema = sema.prepare().expect("preparation must succeed");
        assert_eq!(
            sema.units().get(update).signature().param_modes,
            [
                ryo_core::tir::ParamMode::Inout,
                ryo_core::tir::ParamMode::Move,
                ryo_core::tir::ParamMode::Borrow,
            ]
        );
    }

    #[test]
    fn prepare_rejects_registration_failure() {
        let src = "fn main():\n\tpass\n";
        let (mut uir, mut pool, astgen_diags) = lower(src);
        assert!(astgen_diags.is_empty());
        let mut context = CompilationContext::new();
        let mut first_sink = DiagSink::new();
        drop(Sema::new(
            &uir,
            &mut pool,
            &mut first_sink,
            src,
            Path::new("<test>"),
            &mut context,
        ));
        uir.func_bodies[0].name = pool.intern_str("other");

        let mut sink = DiagSink::new();
        let sema = Sema::new(
            &uir,
            &mut pool,
            &mut sink,
            src,
            Path::new("<test>"),
            &mut context,
        );
        assert!(sema.prepare().is_none());
        let diags = sink.into_diags();
        assert!(
            diags.iter().any(|diag| {
                diag.code == DiagCode::InternalError
                    && diag.message.contains("declaration registration failed")
            }),
            "missing registration failure: {diags:?}"
        );
    }

    #[test]
    #[should_panic(expected = "Sema bodies must be driven before publication")]
    fn finish_before_drive_is_rejected() {
        let src = "fn main():\n\tpass\n";
        let (uir, mut pool, astgen_diags) = lower(src);
        assert!(astgen_diags.is_empty());
        let mut sink = DiagSink::new();
        let mut context = CompilationContext::new();
        let sema = Sema::new(
            &uir,
            &mut pool,
            &mut sink,
            src,
            Path::new("<test>"),
            &mut context,
        );
        sema.prepare().expect("preparation").finish();
    }

    #[test]
    #[should_panic(expected = "Sema bodies can only be driven once")]
    fn repeated_drive_is_rejected() {
        let src = "fn main():\n\tpass\n";
        let (uir, mut pool, astgen_diags) = lower(src);
        assert!(astgen_diags.is_empty());
        let mut sink = DiagSink::new();
        let mut context = CompilationContext::new();
        let mut sema = Sema::new(
            &uir,
            &mut pool,
            &mut sink,
            src,
            Path::new("<test>"),
            &mut context,
        )
        .prepare()
        .expect("preparation");
        sema.drive();
        sema.drive();
    }
}
