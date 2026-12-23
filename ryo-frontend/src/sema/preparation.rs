use super::{
    DeclState, FunctionSig, Sema, SemaReport, TypeNames, check_reserved_name, error_inference,
    resolution, scheduler,
};
#[cfg(test)]
use ryo_core::compilation::CompilationContext;
use ryo_core::compilation::DeclarationContext;
use ryo_core::declaration::{DeclId, DeclarationError, DeclarationIds};
use ryo_core::diag::{Diag, DiagCode, DiagSink};
use ryo_core::tir::Tir;
use ryo_core::types::{InternPool, StringId};
use ryo_core::uir::{Span, Uir, UirBodyMap};
use std::collections::HashMap;
use std::path::Path;

pub(super) struct SemaPreparation<'a> {
    pub(super) uir: &'a Uir,
    sema: Sema<'a>,
    body_map: Option<UirBodyMap>,
}

pub(super) struct PreparedSema<'a> {
    pub(super) uir: &'a Uir,
    sema: Sema<'a>,
    body_map: UirBodyMap,
    driven: bool,
}

impl<'a> SemaPreparation<'a> {
    #[cfg(test)]
    pub(super) fn new(
        uir: &'a Uir,
        pool: &'a mut InternPool,
        sink: &'a mut DiagSink,
        source: &'a str,
        file_path: &'a Path,
        context: &'a mut CompilationContext,
    ) -> Self {
        let (_owned_pool, context) = context.semantic_parts();
        Self::from_declaration_context(uir, pool, sink, source, file_path, context)
    }

    pub(super) fn from_declaration_context(
        uir: &'a Uir,
        pool: &'a mut InternPool,
        sink: &'a mut DiagSink,
        source: &'a str,
        file_path: &'a Path,
        mut context: DeclarationContext<'a>,
    ) -> Self {
        let n = uir.func_bodies.len();
        let (body_map, declaration_ids, units) =
            if resolution::check_nominal_sources(uir, &context, sink).is_some() {
                (None, DeclarationIds::default(), None)
            } else {
                match context.register_declarations(uir, pool) {
                    Ok(registration) => {
                        match super::declaration::DeclarationUnits::new(
                            &registration.ids.functions,
                            &uir.func_bodies,
                        ) {
                            Ok(units) => {
                                (Some(registration.body_map), registration.ids, Some(units))
                            }
                            Err(duplicate) => {
                                let body = &uir.func_bodies[duplicate];
                                sink.emit(Diag::error(
                                    body.span,
                                    DiagCode::InternalError,
                                    format!(
                                        "duplicate declaration identity for '{}'",
                                        pool.str(body.name)
                                    ),
                                ));
                                (Some(registration.body_map), registration.ids, None)
                            }
                        }
                    }
                    Err(error) => {
                        let message = if matches!(error, DeclarationError::InvalidUir(_)) {
                            error.to_string()
                        } else {
                            format!("declaration registration failed: {error}")
                        };
                        sink.emit(Diag::error(Span::EMPTY, DiagCode::InternalError, message));
                        (None, DeclarationIds::default(), None)
                    }
                }
            };
        let mut name_to_decl = HashMap::with_capacity(n);
        for (body, &decl) in uir.func_bodies.iter().zip(&declaration_ids.functions) {
            match name_to_decl.entry(body.name) {
                std::collections::hash_map::Entry::Occupied(_) => {
                    sink.emit(Diag::error(
                        body.span,
                        DiagCode::DuplicateDeclaration,
                        format!(
                            "function '{}' is defined more than once",
                            pool.str(body.name)
                        ),
                    ));
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(decl);
                }
            }
        }
        let names = crate::builtins::BuiltinNameIds::intern(pool);
        let type_names = TypeNames::intern(pool);
        let builtin_by_id = crate::builtins::BUILTINS
            .iter()
            .map(|b| (pool.intern_str(b.name), b))
            .collect();
        let error_declaration_ranks = uir
            .error_decls
            .iter()
            .enumerate()
            .map(|(index, declaration)| {
                (
                    declaration.source_index as usize,
                    declaration
                        .family
                        .map_or(index, |link| link.member as usize),
                )
            })
            .collect();
        let sema = Sema {
            type_exprs: uir.type_expr_view(),
            pool,
            sink,
            context,
            warnings: Vec::new(),
            source,
            file_path,
            declaration_ids,
            error_declaration_ranks,
            units,
            name_to_decl,
            type_names,
            type_expr_cache: None,
            struct_types: HashMap::new(),
            enum_types: HashMap::new(),
            error_types: HashMap::new(),
            error_families: HashMap::new(),
            error_family_types: HashMap::new(),
            failed_error_families: std::collections::HashSet::new(),
            error_family_members: HashMap::new(),
            error_family_owners: HashMap::new(),
            error_family_member_decls: HashMap::new(),
            defined_layouts: std::collections::HashSet::new(),
            names,
            builtin_by_id,
        };
        Self {
            uir,
            sema,
            body_map,
        }
    }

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
            uir: self.uir,
            sema: self.sema,
            body_map,
            driven: false,
        })
    }

    pub(super) fn resolve_signatures(&mut self) {
        let uir = self.uir;
        for index in 0..uir.func_bodies.len() {
            let body = &uir.func_bodies[index];
            let name = body.name;
            let span = body.span;
            let return_expr = body.return_type;
            check_reserved_name(
                self,
                name,
                span,
                "is a reserved builtin and cannot be used as a function name",
            );
            let params = body
                .params
                .iter()
                .map(|param| self.resolve_type_expr(param.type_expr, false))
                .collect();
            let param_modes = body.params.iter().map(|param| param.mode).collect();
            let return_type =
                return_expr.map_or(self.pool.void(), |id| self.resolve_type_expr(id, true));
            let decl = self.declaration_ids.functions[index];
            self.units_mut()
                .get_mut(decl)
                .install_signature(FunctionSig {
                    params,
                    param_modes,
                    return_type,
                });
        }
    }
}

impl<'a> std::ops::Deref for SemaPreparation<'a> {
    type Target = Sema<'a>;

    fn deref(&self) -> &Self::Target {
        &self.sema
    }
}

impl<'a> std::ops::DerefMut for SemaPreparation<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sema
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
                let span = self.units().at_body(index).span();
                let message = format!(
                    "declaration scheduler stalled before analyzing '{}'",
                    self.sema.pool.str(self.units().at_body(index).name())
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
                        name: unit.name(),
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
            .body(self.uir, body_index)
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
    use super::super::DeclState;
    use super::super::tests::lower;
    use super::SemaPreparation;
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
        let sema = SemaPreparation::new(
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
        assert_eq!(sema.units().get(answer).name(), uir.func_bodies[0].name);
        assert_eq!(sema.units().get(answer).span(), uir.func_bodies[0].span);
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
        let sema = SemaPreparation::new(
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
        drop(SemaPreparation::new(
            &uir,
            &mut pool,
            &mut first_sink,
            src,
            Path::new("<test>"),
            &mut context,
        ));
        uir.func_bodies[0].name = pool.intern_str("other");

        let mut sink = DiagSink::new();
        let sema = SemaPreparation::new(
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
        let sema = SemaPreparation::new(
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
        let mut sema = SemaPreparation::new(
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
