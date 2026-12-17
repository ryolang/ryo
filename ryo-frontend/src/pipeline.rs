//! Frontend-owned transitions from typed bodies to cleanup-elaborated Flow.

use ryo_core::declaration::DeclId;
use ryo_core::diag::DiagSink;
use ryo_core::flow::Flow;
use ryo_core::ownership::OwnershipSidecar;
use ryo_core::tir::Tir;
use ryo_core::types::InternPool;

/// Built execution graphs, paired with the typed bodies that produced them.
#[derive(Debug)]
pub struct BuiltProgram {
    tirs: Vec<Tir>,
    flows: Vec<Flow>,
    validation_error: Option<String>,
}

/// Analysis-ready bodies borrow a compatible built artifact.
pub struct AnalysisReady<'a> {
    tirs: &'a [Tir],
    flows: &'a [Flow],
    pool: &'a InternPool,
}

/// Immutable published analysis and cleanup artifacts.
#[derive(Debug)]
pub struct CleanupProgram {
    built: BuiltProgram,
    cleanup: OwnershipSidecar,
    source_clean: bool,
}

/// Validated artifacts and the inputs they must retain through backend emission.
///
/// ```compile_fail
/// use ryo_core::{compilation::CompilationContext, source::SourceId};
/// use ryo_frontend::pipeline::CleanupProgram;
///
/// fn replace_before_emission(program: &CleanupProgram, context: &mut CompilationContext) {
///     let ready = program.require_backend_transition(context).unwrap();
///     context.replace_source(SourceId::NONE, String::new());
///     let _ = ready.tirs();
/// }
/// ```
/// The pool cannot be mutated either:
/// ```compile_fail
/// use ryo_core::compilation::CompilationContext;
/// use ryo_frontend::pipeline::CleanupProgram;
/// fn mutate_pool_before_emission(program: &CleanupProgram, context: &mut CompilationContext) {
///     let ready = program.require_backend_transition(context).unwrap();
///     context.pool_mut().intern_str("blocked");
///     let _ = ready.tirs();
/// }
/// ```
#[must_use = "keep validated artifacts borrowed through backend emission"]
#[derive(Debug)]
pub struct BackendReady<'a> {
    program: &'a CleanupProgram,
    context: &'a ryo_core::compilation::CompilationContext,
    #[cfg(test)]
    synthetic_pool: Option<&'a InternPool>,
}

impl BackendReady<'_> {
    pub fn tirs(&self) -> &[Tir] {
        self.program.tirs()
    }

    pub fn flows(&self) -> &[Flow] {
        self.program.flows()
    }

    pub fn cleanup(&self) -> &OwnershipSidecar {
        self.program.cleanup()
    }

    pub fn pool(&self) -> &InternPool {
        #[cfg(test)]
        if let Some(pool) = self.synthetic_pool {
            return pool;
        }
        self.context.pool()
    }
}

mod validation;
use validation::{require_def_before_use, require_valid_call_names, require_valid_types};

impl BuiltProgram {
    pub fn build(tirs: Vec<Tir>, pool: &InternPool) -> Self {
        let mut validation_error = tirs.iter().find_map(|tir| {
            tir.require_layout(pool)
                .err()
                .or_else(|| require_valid_types(tir, pool).err())
                .or_else(|| require_valid_call_names(tir, pool).err())
                .or_else(|| require_def_before_use(tir, pool).err())
                .or_else(|| tir.require_bindings().err())
        });
        let mut flows = Vec::with_capacity(tirs.len());
        if validation_error.is_none() {
            for tir in &tirs {
                match Flow::try_build(tir, pool) {
                    Ok(flow) => flows.push(flow),
                    Err(error) => {
                        validation_error = Some(error);
                        flows.clear();
                        break;
                    }
                }
            }
        }
        Self {
            tirs,
            flows,
            validation_error,
        }
    }

    pub fn analysis_ready<'a>(&'a self, pool: &'a InternPool) -> Result<AnalysisReady<'a>, String> {
        if let Some(error) = &self.validation_error {
            return Err(error.clone());
        }
        for (tir, flow) in self.tirs.iter().zip(&self.flows) {
            flow.require_layout(pool)?;
            flow.require_bindings(tir, pool)?;
        }
        Ok(AnalysisReady {
            tirs: &self.tirs,
            flows: &self.flows,
            pool,
        })
    }

    pub fn analyze(
        self,
        pool: &InternPool,
        sink: &mut DiagSink,
    ) -> Result<CleanupProgram, crate::ownership::OwnershipError> {
        let ready = self.analysis_ready(pool)?;
        for (tir, flow) in ready.tirs.iter().zip(ready.flows) {
            if tir.return_type != pool.void()
                && !pool.is_error(tir.return_type)
                && flow.has_implicit_fallthrough()
            {
                sink.emit(ryo_core::diag::Diag::error(
                    tir.span,
                    ryo_core::diag::DiagCode::MissingReturn,
                    format!(
                        "missing return: function '{}' expects '{}' but can reach the end of its body without returning",
                        pool.str(tir.name),
                        pool.display(tir.return_type),
                    ),
                ));
            }
        }
        let cleanup = ready.analyze(sink)?;
        Ok(CleanupProgram {
            built: self,
            cleanup,
            source_clean: !sink.has_errors(),
        })
    }
}

impl AnalysisReady<'_> {
    fn analyze(
        self,
        sink: &mut DiagSink,
    ) -> Result<OwnershipSidecar, crate::ownership::OwnershipError> {
        crate::ownership::try_check(self.tirs, self.flows, self.pool, sink)
    }
}

fn require_current_declaration(
    context: &ryo_core::compilation::CompilationContext,
    pool: &InternPool,
    id: DeclId,
    name: ryo_core::types::StringId,
) -> Result<(), String> {
    let declaration = context
        .declarations()
        .function(id)
        .map_err(|error| format!("invalid declaration {id:?}: {error}"))?;
    let registered_name = context
        .declarations()
        .name(id)
        .expect("declaration was just validated");
    if (name.raw() as usize) >= pool.string_count()
        || registered_name.as_bytes() != pool.bytes_payload(name)
    {
        return Err(format!("declaration name mismatch for {id:?}"));
    }
    if declaration.span.source != ryo_core::source::SourceId::NONE {
        context
            .sources()
            .require_current(declaration.span.source)
            .map_err(|error| format!("stale declaration {id:?}: {error}"))?;
    }
    Ok(())
}

fn require_current_error_family_dependencies(
    context: &ryo_core::compilation::CompilationContext,
    pool: &InternPool,
    ty: ryo_core::types::TypeId,
) -> Result<(), String> {
    for dependency in pool.error_family_dependencies(ty) {
        let decl = dependency.declaration;
        let declaration = context
            .declarations()
            .get(decl)
            .map_err(|error| format!("invalid nominal declaration {decl:?}: {error}"))?;
        if declaration.kind != ryo_core::declaration::DeclarationKind::ErrorFamily {
            return Err(format!(
                "nominal declaration kind mismatch for {decl:?}: expected ErrorFamily, found {:?}",
                declaration.kind
            ));
        }
        if declaration.span.source != ryo_core::source::SourceId::NONE {
            context
                .sources()
                .require_current(declaration.span.source)
                .map_err(|error| format!("stale nominal declaration {decl:?}: {error}"))?;
        }
        let current = pool.nominal_type(decl).filter(|&current| {
            current == dependency.revision
                && pool.kind(current) == ryo_core::types::TypeKind::ErrorSet
                && pool.error_set_view(current).members == dependency.members
        });
        if current.is_none() {
            return Err(format!(
                "stale nominal declaration {decl:?}: family revision is no longer current"
            ));
        }
    }
    Ok(())
}

fn require_current_nominal_types(
    context: &ryo_core::compilation::CompilationContext,
    pool: &InternPool,
    tir: &Tir,
    visited: &mut std::collections::HashSet<ryo_core::types::TypeId>,
) -> Result<(), String> {
    let mut pending = Vec::with_capacity(1 + tir.params.len() + tir.instructions.len());
    pending.push(tir.return_type);
    pending.extend(tir.params.iter().map(|param| param.ty));
    pending.extend(tir.bindings().iter().map(|binding| binding.ty));
    pending.extend(tir.instructions.iter().skip(1).map(|inst| inst.ty));
    for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
        let r = ryo_core::tir::TirRef::from_raw(
            u32::try_from(index).expect("TIR instruction index exceeds u32"),
        );
        match inst.tag {
            ryo_core::tir::TirTag::Match => {
                let view = tir
                    .try_match_view(r)
                    .expect("backend transition requires validated match payloads");
                for arm in view.arms() {
                    pending.extend(arm.bindings().map(|binding| binding.ty));
                }
            }
            ryo_core::tir::TirTag::Destructure => {
                let view = tir
                    .try_destructure_view(r)
                    .expect("backend transition requires validated destructure payloads");
                pending.extend(view.fields.iter().map(|field| field.ty));
            }
            _ => {}
        }
    }
    while let Some(ty) = pending.pop() {
        if !visited.insert(ty) {
            continue;
        }
        let kind = pool
            .checked_kind(ty)
            .ok_or_else(|| format!("invalid type handle {}", ty.raw()))?;
        if let Some(decl) = pool.nominal_declaration(ty) {
            if pool.nominal_type(decl) != Some(ty) {
                return Err(format!(
                    "stale nominal declaration {decl:?}: type revision is no longer current"
                ));
            }
            if !pool.is_defined_nominal(ty) {
                return Err(format!(
                    "incomplete nominal declaration {decl:?}: type layout is not defined"
                ));
            }
            let declaration = context
                .declarations()
                .get(decl)
                .map_err(|error| format!("invalid nominal declaration {decl:?}: {error}"))?;
            let expected_kind = match kind {
                ryo_core::types::TypeKind::Struct => ryo_core::declaration::DeclarationKind::Struct,
                ryo_core::types::TypeKind::Enum => ryo_core::declaration::DeclarationKind::Enum,
                ryo_core::types::TypeKind::DeclaredError => {
                    ryo_core::declaration::DeclarationKind::Error
                }
                ryo_core::types::TypeKind::ErrorSet => {
                    ryo_core::declaration::DeclarationKind::ErrorFamily
                }
                _ => {
                    return Err(format!(
                        "nominal declaration {decl:?} has a non-nominal type"
                    ));
                }
            };
            if declaration.kind != expected_kind {
                return Err(format!(
                    "nominal declaration kind mismatch for {decl:?}: expected {expected_kind:?}, found {:?}",
                    declaration.kind
                ));
            }
            if declaration.span.source != ryo_core::source::SourceId::NONE {
                context
                    .sources()
                    .require_current(declaration.span.source)
                    .map_err(|error| format!("stale nominal declaration {decl:?}: {error}"))?;
            }
        }
        match kind {
            ryo_core::types::TypeKind::Struct | ryo_core::types::TypeKind::AnonStruct => {
                pending.extend(
                    pool.struct_view(ty)
                        .fields
                        .into_iter()
                        .map(|field| field.ty),
                );
            }
            ryo_core::types::TypeKind::Enum | ryo_core::types::TypeKind::DeclaredError => {
                pending.extend(
                    pool.enum_view(ty)
                        .variants()
                        .flat_map(|variant| variant.fields.iter().map(|field| field.ty)),
                );
            }
            ryo_core::types::TypeKind::ErrorSet => {
                require_current_error_family_dependencies(context, pool, ty)?;
                pending.extend(pool.error_set_view(ty).members);
            }
            ryo_core::types::TypeKind::ErrorUnion => {
                let view = pool.error_union_view(ty);
                pending.push(view.error_set);
                pending.push(view.success);
            }
            ryo_core::types::TypeKind::InferredErrorUnion => {
                return Err(format!(
                    "inference-only error union {} cannot reach backend preparation",
                    ty.raw()
                ));
            }
            ryo_core::types::TypeKind::View(ryo_core::types::ViewKind::Slice(element)) => {
                pending.push(element);
            }
            _ => {}
        }
    }
    Ok(())
}

impl CleanupProgram {
    pub fn tirs(&self) -> &[Tir] {
        &self.built.tirs
    }
    pub fn flows(&self) -> &[Flow] {
        &self.built.flows
    }
    pub fn cleanup(&self) -> &OwnershipSidecar {
        &self.cleanup
    }

    /// Diagnostics may permit inspection while forbidding backend preparation.
    pub fn require_backend_transition<'a>(
        &'a self,
        context: &'a ryo_core::compilation::CompilationContext,
    ) -> Result<BackendReady<'a>, String> {
        self.validate_backend_transition(context, context.pool())?;
        Ok(BackendReady {
            program: self,
            context,
            #[cfg(test)]
            synthetic_pool: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn require_backend_transition_with_pool<'a>(
        &'a self,
        context: &'a ryo_core::compilation::CompilationContext,
        pool: &'a InternPool,
    ) -> Result<BackendReady<'a>, String> {
        self.validate_backend_transition(context, pool)?;
        Ok(BackendReady {
            program: self,
            context,
            synthetic_pool: Some(pool),
        })
    }

    fn validate_backend_transition(
        &self,
        context: &ryo_core::compilation::CompilationContext,
        pool: &InternPool,
    ) -> Result<(), String> {
        if !self.source_clean {
            return Err("backend preparation requires source without errors".into());
        }
        let mut body_ids = std::collections::HashSet::with_capacity(self.built.tirs.len());
        for (tir, flow) in self.built.tirs.iter().zip(&self.built.flows) {
            if !body_ids.insert(tir.decl) {
                return Err(format!("duplicate backend declaration for {:?}", tir.decl));
            }
            flow.require_layout(pool)?;
            flow.require_bindings(tir, pool)?;
            let cleanup = self
                .cleanup
                .function(tir.decl)
                .ok_or_else(|| format!("missing cleanup artifact for {:?}", tir.decl))?;
            cleanup.require_flow(tir, flow)?;
        }
        if self.cleanup.len() != self.built.tirs.len() {
            return Err("backend requires one Flow and cleanup artifact per body".into());
        }
        let mut visited_types = std::collections::HashSet::new();
        for tir in &self.built.tirs {
            require_current_declaration(context, pool, tir.decl, tir.name)?;
            require_current_nominal_types(context, pool, tir, &mut visited_types)?;
            let declaration = context
                .declarations()
                .function(tir.decl)
                .expect("declaration was just validated");
            if tir.span.source != declaration.span.source {
                return Err(format!(
                    "body source revision does not match declaration {:?}",
                    tir.decl
                ));
            }
        }
        for tir in &self.built.tirs {
            for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
                if inst.tag != ryo_core::tir::TirTag::Call {
                    continue;
                }
                let r = ryo_core::tir::TirRef::from_raw(
                    u32::try_from(index).expect("TIR instruction index exceeds u32"),
                );
                let view = tir.call_view(r);
                if let Some(callee) = view.callee {
                    require_current_declaration(context, pool, callee, view.name)?;
                    if !body_ids.contains(&callee) {
                        return Err(format!(
                            "direct call to {callee:?} has no corresponding body in the backend batch"
                        ));
                    }
                    if ryo_core::builtins::is_runtime_callee(view.name, pool) {
                        return Err(format!(
                            "direct call to {callee:?} conflicts with backend runtime dispatch"
                        ));
                    }
                } else if !ryo_core::builtins::is_runtime_callee(view.name, pool) {
                    return Err(format!(
                        "declaration-free call {:?} is not a registered runtime callee",
                        view.name
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ryo_core::compilation::CompilationContext;
    use ryo_core::declaration::DeclId;
    use ryo_core::extra::ExtraRange;
    use ryo_core::flow::Terminator;
    use ryo_core::tir::{TirBuilder, TirTag};
    use ryo_core::uir::{FuncBody, Uir};

    fn body(pool: &mut InternPool) -> Tir {
        let name = pool.intern_str("main");
        let span = ryo_core::span::Span::EMPTY;
        let mut builder =
            TirBuilder::new(name, vec![], pool.void(), span).with_layout_context(pool);
        let end = builder.return_void(pool.void(), span);
        builder.finish(&[end])
    }

    fn declaration_span(context: &CompilationContext, decl: DeclId) -> ryo_core::span::Span {
        context
            .declarations()
            .get(decl)
            .map(|declaration| declaration.span)
            .unwrap_or(ryo_core::span::Span::EMPTY)
    }

    fn body_with_decl(context: &CompilationContext, pool: &mut InternPool, decl: DeclId) -> Tir {
        body_with_decl_name(context, pool, decl, "main")
    }

    fn body_with_decl_name(
        context: &CompilationContext,
        pool: &mut InternPool,
        decl: DeclId,
        name: &str,
    ) -> Tir {
        let name = pool.intern_str(name);
        let span = declaration_span(context, decl);
        let mut builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(decl)
            .with_layout_context(pool);
        let end = builder.return_void(pool.void(), span);
        builder.finish(&[end])
    }

    fn body_with_call(
        context: &CompilationContext,
        pool: &mut InternPool,
        body_decl: DeclId,
        callee: DeclId,
    ) -> Tir {
        body_with_call_name(context, pool, body_decl, callee, "main")
    }

    fn body_with_call_name(
        context: &CompilationContext,
        pool: &mut InternPool,
        body_decl: DeclId,
        callee: DeclId,
        call_name: &str,
    ) -> Tir {
        let is_print = call_name == "print";
        let name = pool.intern_str("main");
        let call_name = pool.intern_str(call_name);
        let span = declaration_span(context, body_decl);
        let mut builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(body_decl)
            .with_layout_context(pool);
        let (args, modes) = if is_print {
            let arg = builder.str_const(pool.intern_str("fixture"), pool.str_(), span);
            (vec![arg], vec![ryo_core::tir::ParamMode::Borrow])
        } else {
            (Vec::new(), Vec::new())
        };
        let call = builder.call(callee, call_name, &args, &modes, pool.void(), span);
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, span);
        let end = builder.return_void(pool.void(), span);
        builder.finish(&[statement, end])
    }

    fn body_with_builtin(
        context: &CompilationContext,
        pool: &mut InternPool,
        body_decl: DeclId,
    ) -> Tir {
        body_with_builtin_name(context, pool, body_decl, "print")
    }

    fn body_with_builtin_name(
        context: &CompilationContext,
        pool: &mut InternPool,
        body_decl: DeclId,
        call_name: &str,
    ) -> Tir {
        let is_print = call_name == "print";
        let name = pool.intern_str("main");
        let call_name = pool.intern_str(call_name);
        let span = declaration_span(context, body_decl);
        let mut builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(body_decl)
            .with_layout_context(pool);
        let (args, modes) = if is_print {
            let arg = builder.str_const(pool.intern_str("fixture"), pool.str_(), span);
            (vec![arg], vec![ryo_core::tir::ParamMode::Borrow])
        } else {
            (Vec::new(), Vec::new())
        };
        let call = builder.builtin_call(call_name, &args, &modes, pool.void(), span);
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, span);
        let end = builder.return_void(pool.void(), span);
        builder.finish(&[statement, end])
    }

    fn register_declarations(
        context: &mut CompilationContext,
        pool: &mut InternPool,
        names: &[&str],
    ) -> Vec<DeclId> {
        let source = context.register_source(std::path::PathBuf::from("main.ryo"), "source".into());
        let mut uir = Uir::new().with_layout_context(pool);
        for (index, name) in names.iter().enumerate() {
            let start = index * 10;
            uir.func_bodies.push(FuncBody {
                name: pool.intern_str(name),
                params: vec![],
                return_type: None,
                body: ExtraRange { offset: 0, len: 0 },
                span: ryo_core::span::Span::in_source(source, start, start + 4),
            });
        }
        context
            .semantic_parts()
            .1
            .register_declarations(&uir, pool)
            .unwrap()
            .ids
            .functions
    }

    fn register_main(context: &mut CompilationContext, pool: &mut InternPool) -> DeclId {
        register_declarations(context, pool, &["main"])[0]
    }

    fn cleanup_program(tir: Tir, pool: &InternPool) -> CleanupProgram {
        BuiltProgram::build(vec![tir], pool)
            .analyze(pool, &mut DiagSink::new())
            .expect("compatible artifacts")
    }

    fn analyze_diags(tir: Tir, pool: &InternPool) -> Vec<ryo_core::diag::Diag> {
        let mut sink = DiagSink::new();
        BuiltProgram::build(vec![tir], pool)
            .analyze(pool, &mut sink)
            .expect("compatible artifacts");
        sink.into_diags()
    }

    #[test]
    fn backend_rejects_out_of_range_type_handles_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let mut tir = body_with_decl(&context, &mut pool, decl);
        tir.instructions.push(ryo_core::tir::TypedInst {
            tag: TirTag::IntConst,
            ty: ryo_core::types::TypeId::from_raw(u32::MAX),
            data: ryo_core::tir::TirData::Int(1),
        });
        tir.spans.push(ryo_core::span::Span::EMPTY);
        let built = BuiltProgram::build(vec![tir], &pool);

        let error = built
            .analysis_ready(&pool)
            .err()
            .expect("an invalid type handle must block backend preparation");
        assert!(error.contains(&u32::MAX.to_string()), "{error}");
    }

    #[test]
    fn build_rejects_invalid_reachable_call_result_types_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let declarations = register_declarations(&mut context, &mut pool, &["main", "callee"]);
        let mut tir = body_with_call(&context, &mut pool, declarations[0], declarations[1]);
        tir.instructions
            .iter_mut()
            .find(|inst| inst.tag == TirTag::Call)
            .expect("call")
            .ty = ryo_core::types::TypeId::from_raw(u32::MAX);
        let built = BuiltProgram::build(vec![tir], &pool);

        let error = built
            .analysis_ready(&pool)
            .err()
            .expect("an invalid reachable result type must stop analysis");
        assert!(error.contains(&u32::MAX.to_string()), "{error}");
    }

    #[test]
    fn build_rejects_literal_payload_type_mismatches() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let span = ryo_core::span::Span::EMPTY;
        let field = pool.intern_str("value");
        let struct_ty = pool.anon_struct(&[(field, pool.int())]);
        let name = pool.intern_str("main");
        let mut struct_builder = TirBuilder::new(name, vec![], struct_ty, span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let value = struct_builder.int_const(1, pool.int(), span);
        let literal = struct_builder.struct_lit(struct_ty, &[(0, value)], span);
        let end = struct_builder.unary(TirTag::Return, pool.void(), literal, span);
        let mut struct_tir = struct_builder.finish(&[end]);
        struct_tir.instructions[literal.index()].ty = pool.int();

        let enum_name = pool.intern_str("Choice");
        let enum_ty = pool.declare_enum(ryo_core::declaration::DeclId::synthetic(40), enum_name);
        let variant_name = pool.intern_str("A");
        pool.define_enum(
            enum_ty,
            enum_name,
            &[ryo_core::types::EnumVariantDef {
                name: variant_name,
                kind: ryo_core::types::VariantKind::Unit,
                fields: vec![],
            }],
            ryo_core::types::StructFlags::default(),
        );
        let mut enum_builder = TirBuilder::new(name, vec![], enum_ty, span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let literal = enum_builder.enum_lit(enum_ty, 0, false, &[], span);
        let end = enum_builder.unary(TirTag::Return, pool.void(), literal, span);
        let mut enum_tir = enum_builder.finish(&[end]);
        enum_tir.instructions[literal.index()].ty = pool.int();

        for tir in [struct_tir, enum_tir] {
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("literal payload types must agree with instruction types");
            assert!(error.contains("literal type mismatch"), "{error}");
        }
    }

    #[test]
    fn build_rejects_literal_type_kind_mismatches() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let span = ryo_core::span::Span::EMPTY;
        let name = pool.intern_str("main");
        let mut struct_builder = TirBuilder::new(name, vec![], pool.int(), span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let literal = struct_builder.struct_lit(pool.int(), &[], span);
        let end = struct_builder.unary(TirTag::Return, pool.void(), literal, span);
        let struct_tir = struct_builder.finish(&[end]);
        let mut enum_builder = TirBuilder::new(name, vec![], pool.int(), span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let literal = enum_builder.enum_lit(pool.int(), 0, false, &[], span);
        let end = enum_builder.unary(TirTag::Return, pool.void(), literal, span);
        let enum_tir = enum_builder.finish(&[end]);

        for tir in [struct_tir, enum_tir] {
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("literal tags must agree with the resolved type kind");
            assert!(error.contains("literal type kind mismatch"), "{error}");
        }
    }

    #[test]
    fn build_rejects_out_of_range_literal_indices() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let span = ryo_core::span::Span::EMPTY;
        let field = pool.intern_str("value");
        let struct_ty = pool.anon_struct(&[(field, pool.int())]);
        let name = pool.intern_str("main");
        let mut struct_builder = TirBuilder::new(name, vec![], struct_ty, span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let value = struct_builder.int_const(1, pool.int(), span);
        let literal = struct_builder.struct_lit(struct_ty, &[(1, value)], span);
        let end = struct_builder.unary(TirTag::Return, pool.void(), literal, span);
        let struct_tir = struct_builder.finish(&[end]);

        let enum_name = pool.intern_str("Choice");
        let enum_ty = pool.declare_enum(ryo_core::declaration::DeclId::synthetic(40), enum_name);
        let variant_name = pool.intern_str("A");
        pool.define_enum(
            enum_ty,
            enum_name,
            &[ryo_core::types::EnumVariantDef {
                name: variant_name,
                kind: ryo_core::types::VariantKind::Unit,
                fields: vec![],
            }],
            ryo_core::types::StructFlags::default(),
        );
        let mut enum_builder = TirBuilder::new(name, vec![], enum_ty, span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let literal = enum_builder.enum_lit(enum_ty, 1, false, &[], span);
        let end = enum_builder.unary(TirTag::Return, pool.void(), literal, span);
        let enum_tir = enum_builder.finish(&[end]);

        for (tir, expected) in [
            (struct_tir, "literal field index"),
            (enum_tir, "literal variant index"),
        ] {
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("literal indices must be within the resolved layout");
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn build_rejects_malformed_instruction_payloads_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        for tag in [
            TirTag::StructLit,
            TirTag::EnumLit,
            TirTag::Match,
            TirTag::Destructure,
            TirTag::Call,
        ] {
            let mut tir = body_with_decl(&context, &mut pool, decl);
            tir.instructions.push(ryo_core::tir::TypedInst {
                tag,
                ty: pool.int(),
                data: ryo_core::tir::TirData::Extra(ExtraRange { offset: 0, len: 0 }),
            });
            tir.spans.push(ryo_core::span::Span::EMPTY);

            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("malformed instruction payloads must stop analysis");
            assert!(error.contains("malformed"), "{error}");
        }
    }

    #[test]
    fn build_rejects_dangling_operands_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let span = ryo_core::span::Span::EMPTY;
        let name = pool.intern_str("main");
        let mut loop_builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let condition = loop_builder.int_const(1, pool.int(), span);
        let loop_ref = loop_builder.while_loop(condition, &[], pool.void(), span);
        let mut loop_tir = loop_builder.finish(&[loop_ref]);
        loop_tir.extra[0] = loop_tir.instructions.len() as u32;
        let mut call_tir = body_with_builtin(&context, &mut pool, decl);
        let call = call_tir
            .instructions
            .iter()
            .position(|inst| inst.tag == TirTag::Call)
            .expect("call");
        let range = match call_tir.instructions[call].data {
            ryo_core::tir::TirData::Extra(range) => range,
            _ => unreachable!(),
        };
        call_tir.extra[range.offset as usize + 4] = call_tir.instructions.len() as u32;

        let field = pool.intern_str("value");
        let struct_ty = pool.anon_struct(&[(field, pool.int())]);
        let mut struct_builder = TirBuilder::new(name, vec![], struct_ty, span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let value = struct_builder.int_const(1, pool.int(), span);
        let literal = struct_builder.struct_lit(struct_ty, &[(0, value)], span);
        let end = struct_builder.unary(TirTag::Return, pool.void(), literal, span);
        let mut struct_tir = struct_builder.finish(&[end]);
        struct_tir.extra[3] = struct_tir.instructions.len() as u32;

        let enum_name = pool.intern_str("Choice");
        let enum_ty = pool.declare_enum(ryo_core::declaration::DeclId::synthetic(40), enum_name);
        let variant_name = pool.intern_str("A");
        pool.define_enum(
            enum_ty,
            enum_name,
            &[ryo_core::types::EnumVariantDef {
                name: variant_name,
                kind: ryo_core::types::VariantKind::Tuple,
                fields: vec![(field, pool.int())],
            }],
            ryo_core::types::StructFlags::default(),
        );
        let mut enum_builder = TirBuilder::new(name, vec![], enum_ty, span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let value = enum_builder.int_const(1, pool.int(), span);
        let literal = enum_builder.enum_lit(enum_ty, 0, false, &[(0, value)], span);
        let end = enum_builder.unary(TirTag::Return, pool.void(), literal, span);
        let mut enum_tir = enum_builder.finish(&[end]);
        enum_tir.extra[5] = enum_tir.instructions.len() as u32;

        for tir in [loop_tir, call_tir, struct_tir, enum_tir] {
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("dangling operands must stop analysis");
            assert!(
                error.contains("dangling") || error.contains("malformed"),
                "{error}"
            );
        }
    }

    #[test]
    fn build_rejects_self_referential_operands_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let span = ryo_core::span::Span::EMPTY;
        let name = pool.intern_str("main");

        let mut call_builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let arg = call_builder.str_const(pool.intern_str("fixture"), pool.str_(), span);
        let call = call_builder.builtin_call(
            pool.intern_str("print"),
            &[arg],
            &[ryo_core::tir::ParamMode::Borrow],
            pool.void(),
            span,
        );
        let mut call_tir = call_builder.finish(&[]);
        let range = match call_tir.instructions[call.index()].data {
            ryo_core::tir::TirData::Extra(range) => range,
            _ => unreachable!(),
        };
        call_tir.extra[range.offset as usize + 4] = call.raw();

        let field = pool.intern_str("value");
        let struct_ty = pool.anon_struct(&[(field, pool.int())]);
        let mut struct_builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let value = struct_builder.int_const(1, pool.int(), span);
        let literal = struct_builder.struct_lit(struct_ty, &[(0, value)], span);
        let mut struct_tir = struct_builder.finish(&[]);
        struct_tir.extra[3] = literal.raw();

        let enum_name = pool.intern_str("Choice");
        let enum_ty = pool.declare_enum(ryo_core::declaration::DeclId::synthetic(40), enum_name);
        let variant_name = pool.intern_str("A");
        pool.define_enum(
            enum_ty,
            enum_name,
            &[ryo_core::types::EnumVariantDef {
                name: variant_name,
                kind: ryo_core::types::VariantKind::Tuple,
                fields: vec![(field, pool.int())],
            }],
            ryo_core::types::StructFlags::default(),
        );
        let mut enum_builder = TirBuilder::new(name, vec![], pool.void(), span)
            .with_decl(decl)
            .with_layout_context(&pool);
        let value = enum_builder.int_const(1, pool.int(), span);
        let literal = enum_builder.enum_lit(enum_ty, 0, false, &[(0, value)], span);
        let mut enum_tir = enum_builder.finish(&[]);
        enum_tir.extra[5] = literal.raw();

        for tir in [call_tir, struct_tir, enum_tir] {
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("self-referential operands must stop analysis");
            assert!(error.contains("precede"), "{error}");
        }
    }

    #[test]
    fn build_rejects_invalid_top_level_body_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);

        let mut invalid_ref = body_with_decl(&context, &mut pool, decl);
        invalid_ref.extra[invalid_ref.body.offset as usize] = invalid_ref.instructions.len() as u32;
        let mut invalid_range = body_with_decl(&context, &mut pool, decl);
        invalid_range.body.offset = u32::MAX;

        for tir in [invalid_ref, invalid_range] {
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("invalid top-level body roots must stop analysis");
            assert!(error.contains("body"), "{error}");
        }

        let mut empty = body_with_decl(&context, &mut pool, decl);
        empty.body.len = 0;
        assert!(
            BuiltProgram::build(vec![empty], &pool)
                .analysis_ready(&pool)
                .is_ok()
        );
    }

    #[test]
    fn build_rejects_inline_payload_tag_mismatches_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        for tag in [
            TirTag::IntConst,
            TirTag::FloatConst,
            TirTag::BoolConst,
            TirTag::StrConst,
            TirTag::BytesConst,
            TirTag::Var,
            TirTag::IAdd,
            TirTag::ISub,
            TirTag::IMul,
            TirTag::ISDiv,
            TirTag::IMod,
            TirTag::ICmpEq,
            TirTag::ICmpNe,
            TirTag::ICmpLt,
            TirTag::ICmpLe,
            TirTag::ICmpGt,
            TirTag::ICmpGe,
            TirTag::StrConcat,
            TirTag::StrCmpEq,
            TirTag::StrCmpNe,
            TirTag::BytesConcat,
            TirTag::BytesCmpEq,
            TirTag::BytesCmpNe,
            TirTag::BytesIndex,
            TirTag::StructEq,
            TirTag::StructNe,
            TirTag::EnumEq,
            TirTag::EnumNe,
            TirTag::StrLen,
            TirTag::FAdd,
            TirTag::FSub,
            TirTag::FMul,
            TirTag::FDiv,
            TirTag::FCmpEq,
            TirTag::FCmpNe,
            TirTag::FCmpLt,
            TirTag::FCmpLe,
            TirTag::FCmpGt,
            TirTag::FCmpGe,
            TirTag::INeg,
            TirTag::FNeg,
            TirTag::Slice,
            TirTag::ToView,
            TirTag::ViewAsOwner,
            TirTag::DebugRepr,
            TirTag::ErrorMessage,
            TirTag::Return,
            TirTag::ReturnVoid,
            TirTag::ExprStmt,
            TirTag::BoolAnd,
            TirTag::BoolOr,
            TirTag::BoolNot,
            TirTag::Break,
            TirTag::Continue,
            TirTag::Unreachable,
            TirTag::ErrorUnionCoerce,
            TirTag::FieldAccess,
        ] {
            let mut tir = body_with_decl(&context, &mut pool, decl);
            tir.instructions.push(ryo_core::tir::TypedInst {
                tag,
                ty: pool.int(),
                data: if tag == TirTag::IntConst {
                    ryo_core::tir::TirData::None
                } else {
                    ryo_core::tir::TirData::Int(1)
                },
            });
            tir.spans.push(ryo_core::span::Span::EMPTY);

            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("tag-to-payload mismatches must stop analysis");
            assert!(error.contains("malformed"), "{tag:?}: {error}");
        }
    }

    #[test]
    fn build_rejects_non_extra_instruction_payloads_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        for tag in [
            TirTag::Call,
            TirTag::StructLit,
            TirTag::EnumLit,
            TirTag::Match,
            TirTag::Destructure,
            TirTag::VarDecl,
            TirTag::Assign,
            TirTag::CompoundAssign,
            TirTag::FieldAssign,
            TirTag::CompoundFieldAssign,
            TirTag::WhileLoop,
            TirTag::ForRange,
            TirTag::IfStmt,
        ] {
            let mut tir = body_with_decl(&context, &mut pool, decl);
            tir.instructions.push(ryo_core::tir::TypedInst {
                tag,
                ty: pool.int(),
                data: ryo_core::tir::TirData::Int(1),
            });
            tir.spans.push(ryo_core::span::Span::EMPTY);

            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("non-extra payloads must stop analysis");
            assert!(error.contains("malformed"), "{error}");
        }
    }

    #[test]
    fn build_rejects_truncated_statement_payloads_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        for tag in [
            TirTag::VarDecl,
            TirTag::Assign,
            TirTag::CompoundAssign,
            TirTag::FieldAssign,
            TirTag::CompoundFieldAssign,
            TirTag::WhileLoop,
            TirTag::ForRange,
            TirTag::IfStmt,
        ] {
            let mut tir = body_with_decl(&context, &mut pool, decl);
            tir.instructions.push(ryo_core::tir::TypedInst {
                tag,
                ty: pool.int(),
                data: ryo_core::tir::TirData::Extra(ExtraRange { offset: 0, len: 1 }),
            });
            tir.spans.push(ryo_core::span::Span::EMPTY);

            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("truncated statement payloads must stop analysis");
            assert!(error.contains("malformed"), "{error}");
        }
    }

    #[test]
    fn build_rejects_invalid_match_binding_types_without_panicking() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let span = ryo_core::span::Span::EMPTY;
        let enum_name = pool.intern_str("Choice");
        let enum_ty = pool.declare_enum(ryo_core::declaration::DeclId::synthetic(40), enum_name);
        let variant_name = pool.intern_str("A");
        let field_name = pool.intern_str("0");
        pool.define_enum(
            enum_ty,
            enum_name,
            &[ryo_core::types::EnumVariantDef {
                name: variant_name,
                kind: ryo_core::types::VariantKind::Tuple,
                fields: vec![(field_name, pool.str_())],
            }],
            ryo_core::types::StructFlags::default(),
        );
        let incomplete_name = pool.intern_str("Incomplete");
        let incomplete = pool.declare_struct(
            ryo_core::declaration::DeclId::synthetic(41),
            incomplete_name,
        );
        for (binding_ty, expected) in [
            (
                ryo_core::types::TypeId::from_raw(u32::MAX),
                "invalid type handle",
            ),
            (incomplete, "incomplete nominal type"),
        ] {
            let mut builder = TirBuilder::new(pool.intern_str("main"), vec![], pool.str_(), span)
                .with_decl(decl)
                .with_layout_context(&pool);
            let text = builder.str_const(pool.intern_str("payload"), pool.str_(), span);
            let scrutinee = builder.enum_lit(enum_ty, 0, false, &[(0, text)], span);
            let binding = builder.register_binding(ryo_core::tir::BindingInfo::new(
                pool.intern_str("value"),
                pool.str_(),
                ryo_core::tir::BindingKind::Local {
                    mutable: false,
                    borrowed: false,
                },
                ryo_core::tir::ScopeId::from_index(0),
                span,
            ));
            let body = builder.var(binding, pool.str_(), span);
            let bindings = [ryo_core::tir::MatchBinding {
                field_index: 0,
                id: binding,
                ty: binding_ty,
            }];
            let matched = builder.match_expr(
                scrutinee,
                pool.str_(),
                &[ryo_core::tir::TypedMatchArm {
                    span,
                    discriminant: ryo_core::tir::Discriminant::Variant(0),
                    bindings: &bindings,
                    guards: &[],
                    body: ryo_core::tir::TypedMatchBody::Expr(body),
                }],
                span,
            );
            let end = builder.unary(TirTag::Return, pool.void(), matched, span);
            let tir = builder.finish(&[end]);

            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("invalid match binding types must stop analysis");
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn backend_rejects_inference_only_error_unions() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let decl = register_main(&mut context, &mut pool);
        let mut tir = body_with_decl(&context, &mut pool, decl);
        tir.return_type = pool.inferred_error_union(pool.int());
        let analyzed = cleanup_program(tir, &pool);

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("provisional inferred unions must not reach ABI lowering");
        assert!(error.contains("inference-only error union"), "{error}");
    }

    #[test]
    fn nonvoid_fallthrough_reports_missing_return_at_flow_boundary() {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let name = pool.intern_str("f");
        let tir = TirBuilder::new(name, vec![], pool.int(), span)
            .with_layout_context(&pool)
            .finish(&[]);

        let mut sink = DiagSink::new();
        let analyzed = BuiltProgram::build(vec![tir], &pool)
            .analyze(&pool, &mut sink)
            .expect("compatible artifacts");
        let diags = sink.into_diags();
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, ryo_core::diag::DiagCode::MissingReturn);
        assert_eq!(diags[0].span, span);
        assert_eq!(
            diags[0].message,
            "missing return: function 'f' expects 'int' but can reach the end of its body without returning"
        );
        let error = analyzed
            .require_backend_transition_with_pool(&CompilationContext::new(), &pool)
            .expect_err("the new diagnostic must block backend publication");
        assert!(error.contains("source without errors"), "{error}");

        let name = pool.intern_str("explicit");
        let mut builder =
            TirBuilder::new(name, vec![], pool.int(), span).with_layout_context(&pool);
        let one = builder.int_const(1, pool.int(), span);
        let ret = builder.unary(TirTag::Return, pool.void(), one, span);
        let explicit = builder.finish(&[ret]);
        assert!(
            !analyze_diags(explicit, &pool)
                .iter()
                .any(|diag| { diag.code == ryo_core::diag::DiagCode::MissingReturn })
        );

        let name = pool.intern_str("diverging");
        let callee = pool.intern_str("die");
        let mut builder =
            TirBuilder::new(name, vec![], pool.int(), span).with_layout_context(&pool);
        let call = builder.call(DeclId::NONE, callee, &[], &[], pool.never(), span);
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, span);
        let diverging = builder.finish(&[statement]);
        assert!(
            !analyze_diags(diverging, &pool)
                .iter()
                .any(|diag| { diag.code == ryo_core::diag::DiagCode::MissingReturn })
        );
    }

    #[test]
    fn flow_fallthrough_ignores_divergence_loops_and_recovery() {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let int = pool.int();
        let void = pool.void();
        let never = pool.never();
        let bool_ty = pool.bool_();
        let mut fixtures = Vec::new();

        let name = pool.intern_str("diverging");
        let callee = pool.intern_str("die");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let call = builder.call(DeclId::NONE, callee, &[], &[], never, span);
        let statement = builder.unary(TirTag::ExprStmt, void, call, span);
        fixtures.push(("diverging call", builder.finish(&[statement]), false));

        let name = pool.intern_str("loop_backedge");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let cond = builder.bool_const(true, bool_ty, span);
        let loop_ = builder.while_loop(cond, &[], void, span);
        let zero = builder.int_const(0, int, span);
        let ret = builder.unary(TirTag::Return, void, zero, span);
        fixtures.push(("loop backedge", builder.finish(&[loop_, ret]), false));

        let name = pool.intern_str("break_continue");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let loop_cond = builder.bool_const(true, bool_ty, span);
        let branch_cond = builder.bool_const(true, bool_ty, span);
        let break_ = builder.break_stmt(never, span);
        let continue_ = builder.continue_stmt(never, span);
        let if_ = builder.if_stmt(branch_cond, &[break_], &[], Some(&[continue_]), void, span);
        let loop_ = builder.while_loop(loop_cond, &[if_], void, span);
        let zero = builder.int_const(0, int, span);
        let ret = builder.unary(TirTag::Return, void, zero, span);
        fixtures.push(("break/continue", builder.finish(&[loop_, ret]), false));

        let name = pool.intern_str("unreachable");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let unreachable = builder.unreachable(never, span);
        fixtures.push((
            "explicit Unreachable",
            builder.finish(&[unreachable]),
            false,
        ));

        let name = pool.intern_str("void");
        let builder = TirBuilder::new(name, vec![], void, span).with_layout_context(&pool);
        fixtures.push(("void return", builder.finish(&[]), true));

        let name = pool.intern_str("recovery");
        let error = pool.error_type();
        let builder = TirBuilder::new(name, vec![], error, span).with_layout_context(&pool);
        fixtures.push(("error return recovery", builder.finish(&[]), true));

        for (case, tir, implicit_fallthrough) in fixtures {
            let flow = Flow::build(&tir, &pool);
            assert_eq!(
                flow.has_implicit_fallthrough(),
                implicit_fallthrough,
                "{case}"
            );
            match case {
                "loop backedge" => assert!(
                    flow.forward_order()
                        .any(|block| matches!(flow.term(block), Terminator::Backedge { .. })),
                    "fixture must contain a backedge"
                ),
                "break/continue" => {
                    assert!(
                        flow.forward_order()
                            .any(|block| { matches!(flow.term(block), Terminator::Break { .. }) })
                    );
                    assert!(
                        flow.forward_order().any(|block| {
                            matches!(flow.term(block), Terminator::Continue { .. })
                        })
                    );
                }
                _ => {}
            }
            let diags = analyze_diags(tir, &pool);
            assert!(
                !diags
                    .iter()
                    .any(|diag| diag.code == ryo_core::diag::DiagCode::MissingReturn),
                "{case}: {diags:?}"
            );
        }
    }

    #[test]
    fn analysis_rejects_another_body_with_equal_indices() {
        let mut pool = InternPool::new();
        let first = body(&mut pool);
        let second = body(&mut pool);
        let flow = Flow::build(&first, &pool);
        assert!(
            crate::ownership::try_check(&[second], &[flow], &pool, &mut DiagSink::new()).is_err()
        );
    }

    #[test]
    fn failed_analysis_does_not_publish_cleanup_program() {
        let mut pool = InternPool::new();
        let first = body(&mut pool);
        let second = body(&mut pool);
        let flow = Flow::build(&first, &pool);
        let built = BuiltProgram {
            tirs: vec![second],
            flows: vec![flow],
            validation_error: None,
        };

        let result = built.analyze(&pool, &mut DiagSink::new());

        assert!(matches!(
            result,
            Err(crate::ownership::OwnershipError::IncompatibleArtifacts(_))
        ));
    }

    #[test]
    fn invalid_source_allows_inspection_and_rejects_backend_transition() {
        let mut pool = InternPool::new();
        let context = CompilationContext::new();
        let tir = body(&mut pool);
        let mut sink = DiagSink::new();
        sink.emit(ryo_core::diag::Diag::error(
            tir.span,
            ryo_core::diag::DiagCode::TypeMismatch,
            "invalid body",
        ));
        let analyzed = BuiltProgram::build(vec![tir], &pool)
            .analyze(&pool, &mut sink)
            .expect("compatible artifacts");
        assert_eq!(analyzed.tirs().len(), 1);
        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("source errors must block backend preparation");
        assert!(error.contains("source without errors"), "{error}");
        #[cfg(debug_assertions)]
        assert_eq!(
            analyzed
                .cleanup()
                .function(analyzed.tirs()[0].decl)
                .unwrap()
                .validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Skipped
        );
    }

    #[test]
    fn backend_rejects_another_layout_context_before_resolving_names() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let analyzed = cleanup_program(body_with_builtin(&context, &mut pool, local), &pool);
        let mut other_pool = InternPool::new();
        other_pool.intern_str("main");
        other_pool.intern_str("print");

        let error = analyzed
            .require_backend_transition_with_pool(&context, &other_pool)
            .expect_err("Flow must not accept another intern pool");
        assert!(error.contains("type and layout context"), "{error}");
    }

    #[test]
    fn unbound_tir_cannot_build_flow() {
        let mut pool = InternPool::new();
        let name = pool.intern_str("main");
        let span = ryo_core::span::Span::EMPTY;
        let mut builder = TirBuilder::new(name, vec![], pool.void(), span);
        let end = builder.return_void(pool.void(), span);
        let tir = builder.finish(&[end]);

        let error = BuiltProgram::build(vec![tir], &pool)
            .analyze(&pool, &mut DiagSink::new())
            .expect_err("an unbound body must not acquire a pool through Flow");
        assert!(format!("{error:?}").contains("TIR belongs"), "{error:?}");
    }

    #[test]
    fn backend_rejects_missing_and_foreign_declarations() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let mut foreign_context = CompilationContext::new();
        let foreign = register_main(&mut foreign_context, &mut pool);

        for (label, tir) in [
            ("missing body identity", body(&mut pool)),
            (
                "foreign body identity",
                body_with_decl(&context, &mut pool, foreign),
            ),
            (
                "missing call identity",
                body_with_call(&context, &mut pool, local, DeclId::NONE),
            ),
            (
                "foreign call identity",
                body_with_call(&context, &mut pool, local, foreign),
            ),
        ] {
            let analyzed = cleanup_program(tir, &pool);
            let error = analyzed
                .require_backend_transition_with_pool(&context, &pool)
                .expect_err(label);
            assert!(error.contains("declaration"), "{label}: {error}");
        }
    }

    #[test]
    fn backend_requires_matching_sourceless_provenance() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let mut sourceless_uir = Uir::new().with_layout_context(&pool);
        sourceless_uir.func_bodies.push(FuncBody {
            name: pool.intern_str("main"),
            params: vec![],
            return_type: None,
            body: ExtraRange { offset: 0, len: 0 },
            span: ryo_core::span::Span::EMPTY,
        });
        let sourceless = context
            .semantic_parts()
            .1
            .register_declarations(&sourceless_uir, &pool)
            .unwrap()
            .functions[0];
        let accepted = cleanup_program(body_with_decl(&context, &mut pool, sourceless), &pool);
        assert!(
            accepted
                .require_backend_transition_with_pool(&context, &pool)
                .is_ok()
        );

        let source = context.register_source(std::path::PathBuf::from("main.ryo"), "source".into());
        let mut sourced_body = body_with_decl(&context, &mut pool, sourceless);
        sourced_body.span = ryo_core::span::Span::in_source(source, 0, 0);
        let rejected = cleanup_program(sourced_body, &pool);
        assert!(
            rejected
                .require_backend_transition_with_pool(&context, &pool)
                .expect_err("a source-less declaration must not accept a sourced body")
                .contains("source revision")
        );

        let sourced = register_main(&mut context, &mut pool);
        let mut sourceless_body = body_with_decl(&context, &mut pool, sourced);
        sourceless_body.span = ryo_core::span::Span::EMPTY;
        let rejected = cleanup_program(sourceless_body, &pool);
        assert!(
            rejected
                .require_backend_transition_with_pool(&context, &pool)
                .expect_err("a sourced declaration must not accept a source-less body")
                .contains("source revision")
        );
    }

    #[test]
    fn backend_accepts_registered_and_builtin_calls() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);

        let direct = cleanup_program(body_with_call(&context, &mut pool, local, local), &pool);
        assert!(
            direct
                .require_backend_transition_with_pool(&context, &pool)
                .is_ok()
        );
        let builtin = cleanup_program(body_with_builtin(&context, &mut pool, local), &pool);
        assert!(
            builtin
                .require_backend_transition_with_pool(&context, &pool)
                .is_ok()
        );
    }

    #[test]
    fn backend_accepts_same_revision_names_from_another_pool() {
        let mut context = CompilationContext::new();
        let mut first_pool = InternPool::new();
        let decl = register_main(&mut context, &mut first_pool);
        let span = context.declarations().get(decl).unwrap().span;
        let first_name = first_pool.find_str("main").unwrap();
        let mut second_pool = InternPool::new();
        second_pool.intern_str("padding");
        let second_name = second_pool.intern_str("main");
        assert_ne!(first_name, second_name);
        let mut second_uir = Uir::new().with_layout_context(&second_pool);
        second_uir.func_bodies.push(FuncBody {
            name: second_name,
            params: vec![],
            return_type: None,
            body: ExtraRange { offset: 0, len: 0 },
            span,
        });
        assert_eq!(
            context
                .semantic_parts()
                .1
                .register_declarations(&second_uir, &second_pool)
                .expect("identical name text must register")
                .functions,
            vec![decl]
        );
        let tir = body_with_decl(&context, &mut second_pool, decl);
        let analyzed = cleanup_program(tir, &second_pool);

        assert!(
            analyzed
                .require_backend_transition_with_pool(&context, &second_pool)
                .is_ok()
        );
    }

    #[test]
    fn backend_rejects_calls_without_their_declared_body() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let declarations = register_declarations(&mut context, &mut pool, &["main", "other"]);
        let tir = body_with_call_name(
            &context,
            &mut pool,
            declarations[0],
            declarations[1],
            "other",
        );
        let analyzed = BuiltProgram::build(vec![tir], &pool)
            .analyze(&pool, &mut DiagSink::new())
            .expect("compatible artifacts");

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("every direct callee needs a body in the backend batch");
        assert!(error.contains("backend batch"), "{error}");
    }

    #[test]
    fn backend_accepts_same_named_declarations_with_distinct_ids() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let declarations = register_declarations(&mut context, &mut pool, &["main", "main"]);
        let tirs = vec![
            body_with_decl(&context, &mut pool, declarations[0]),
            body_with_decl(&context, &mut pool, declarations[1]),
        ];
        let analyzed = BuiltProgram::build(tirs, &pool)
            .analyze(&pool, &mut DiagSink::new())
            .expect("compatible artifacts");

        let _ready = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect("declaration identity, not source spelling, disambiguates backend bodies");
    }

    #[test]
    fn backend_rejects_duplicate_declaration_ids() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let declarations = register_declarations(&mut context, &mut pool, &["main"]);
        let tirs = vec![
            body_with_decl(&context, &mut pool, declarations[0]),
            body_with_decl(&context, &mut pool, declarations[0]),
        ];
        let built = BuiltProgram::build(tirs, &pool);
        let cleanup = crate::ownership::check(
            &built.tirs[..1],
            &built.flows[..1],
            &pool,
            &mut DiagSink::new(),
        );
        let analyzed = CleanupProgram {
            built,
            cleanup,
            source_clean: true,
        };

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("one declaration identity cannot have two backend bodies");
        assert!(error.contains("duplicate backend declaration"), "{error}");
    }

    #[test]
    fn backend_rejects_missing_cleanup_artifact() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let decl = register_main(&mut context, &mut pool);
        let mut analyzed = cleanup_program(body_with_decl(&context, &mut pool, decl), &pool);
        analyzed.cleanup = OwnershipSidecar::default();

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("every declaration requires its cleanup artifact");
        assert!(error.contains("missing cleanup artifact"), "{error}");
    }

    #[test]
    fn backend_rejects_extra_cleanup_artifact() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let decl = register_main(&mut context, &mut pool);
        let mut analyzed = cleanup_program(body_with_decl(&context, &mut pool, decl), &pool);
        analyzed
            .cleanup
            .insert(
                DeclId::synthetic(0),
                ryo_core::ownership::FunctionSidecar::new(pool.intern_str("extra"), 1),
            )
            .unwrap();

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("an unmatched cleanup artifact must not be hidden in the batch");
        assert!(error.contains("cleanup artifact per body"), "{error}");
    }

    #[test]
    fn backend_rejects_stale_declarations() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let analyzed = cleanup_program(body_with_call(&context, &mut pool, local, local), &pool);
        let old_source = context.declarations().get(local).unwrap().span.source;
        context
            .replace_source(old_source, "replacement".into())
            .unwrap();

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("old-revision artifacts must not be executable");
        assert!(error.contains("declaration"), "{error}");
    }

    #[test]
    fn backend_rejects_body_from_another_source_revision() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let old_decl = register_main(&mut context, &mut pool);
        let old_span = context.declarations().get(old_decl).unwrap().span;
        let new_source = context
            .replace_source(old_span.source, "replacement".into())
            .unwrap();
        let mut new_uir = Uir::new().with_layout_context(&pool);
        new_uir.func_bodies.push(FuncBody {
            name: pool.intern_str("main"),
            params: vec![],
            return_type: None,
            body: ExtraRange { offset: 0, len: 0 },
            span: ryo_core::span::Span::in_source(new_source, 0, 4),
        });
        let new_decl = context
            .semantic_parts()
            .1
            .register_declarations(&new_uir, &pool)
            .unwrap()
            .functions[0];
        let mut stale_body = body_with_decl(&context, &mut pool, new_decl);
        stale_body.span = old_span;
        let analyzed = cleanup_program(stale_body, &pool);

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("a current declaration must not validate an old body");
        assert!(error.contains("source revision"), "{error}");
    }

    #[test]
    fn build_rejects_invalid_call_names_before_flow() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let mut other = InternPool::new();
        for index in 0..32 {
            other.intern_str(&format!("padding{index}"));
        }
        let out_of_range = other.intern_str("invalid");
        let non_utf8 = pool.intern_bytes(&[0xff]);

        for name in [out_of_range, non_utf8] {
            let mut tir = body_with_builtin(&context, &mut pool, local);
            let call_index = tir
                .instructions
                .iter()
                .position(|inst| inst.tag == TirTag::Call)
                .expect("fixture must contain a call");
            let ryo_core::tir::TirData::Extra(range) = tir.instructions[call_index].data else {
                unreachable!("calls carry extra payloads")
            };
            tir.extra[range.as_range().start + 2] = name.raw();

            let error = BuiltProgram::build(vec![tir], &pool)
                .analyze(&pool, &mut DiagSink::new())
                .expect_err("invalid call names must fail before Flow construction");
            assert!(format!("{error:?}").contains("call name"), "{error:?}");
        }
    }

    #[test]
    fn build_rejects_unregistered_binding_before_flow() {
        let mut pool = InternPool::new();
        let name = pool.intern_str("main");
        let span = ryo_core::span::Span::EMPTY;
        let mut builder =
            TirBuilder::new(name, vec![], pool.void(), span).with_layout_context(&pool);
        let read = builder.var(ryo_core::tir::BindingId::from_index(99), pool.int(), span);
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), read, span);
        let tir = builder.finish(&[statement]);

        let error = BuiltProgram::build(vec![tir], &pool)
            .analyze(&pool, &mut DiagSink::new())
            .expect_err("unregistered binding IDs must fail before Flow construction");
        assert!(
            format!("{error:?}").contains("unregistered binding 99"),
            "{error:?}"
        );
    }

    #[test]
    fn build_rejects_invalid_tir_name_handles() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let mut other = InternPool::new();
        for index in 0..32 {
            other.intern_str(&format!("padding{index}"));
        }
        let out_of_range = other.intern_str("main");
        let non_utf8 = pool.intern_bytes(&[0xff]);

        for name in [out_of_range, non_utf8] {
            let mut tir = body_with_decl(&context, &mut pool, local);
            tir.name = name;
            let error = BuiltProgram::build(vec![tir], &pool)
                .analysis_ready(&pool)
                .err()
                .expect("invalid TIR names must stop analysis");
            assert!(error.contains("string handle"), "{error}");
        }
    }

    #[test]
    fn backend_rejects_mismatched_declaration_names() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let declarations = register_declarations(&mut context, &mut pool, &["main", "other"]);
        let main = declarations[0];

        let body = cleanup_program(
            body_with_decl_name(&context, &mut pool, main, "other"),
            &pool,
        );
        assert!(
            body.require_backend_transition_with_pool(&context, &pool)
                .expect_err("body name must match its declaration")
                .contains("declaration")
        );
        let call = cleanup_program(
            body_with_call_name(&context, &mut pool, main, main, "other"),
            &pool,
        );
        assert!(
            call.require_backend_transition_with_pool(&context, &pool)
                .expect_err("call name must match its declaration")
                .contains("declaration")
        );
    }

    #[test]
    fn backend_rejects_direct_calls_to_runtime_dispatched_names() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let declarations = register_declarations(&mut context, &mut pool, &["main", "print"]);
        let tirs = vec![
            body_with_call_name(
                &context,
                &mut pool,
                declarations[0],
                declarations[1],
                "print",
            ),
            body_with_decl_name(&context, &mut pool, declarations[1], "print"),
        ];
        let analyzed = BuiltProgram::build(tirs, &pool)
            .analyze(&pool, &mut DiagSink::new())
            .expect("compatible artifacts");

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("direct calls must not resolve to a different runtime target");
        assert!(error.contains("runtime dispatch"), "{error}");
    }

    #[test]
    fn backend_rejects_source_only_builtin_calls() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);

        for name in ["assert", "panic"] {
            let analyzed = cleanup_program(
                body_with_builtin_name(&context, &mut pool, local, name),
                &pool,
            );
            let error = analyzed
                .require_backend_transition_with_pool(&context, &pool)
                .expect_err("source-only builtins have no direct runtime target");
            assert!(error.contains("runtime callee"), "{name}: {error}");
        }
    }

    #[test]
    fn backend_rejects_unknown_declaration_free_calls() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let analyzed = cleanup_program(
            body_with_builtin_name(&context, &mut pool, local, "main"),
            &pool,
        );

        let error = analyzed
            .require_backend_transition_with_pool(&context, &pool)
            .expect_err("a user function is not a declaration-free runtime callee");
        assert!(error.contains("declaration"), "{error}");
    }

    #[test]
    fn flow_backedge_without_trailing_return_has_no_implicit_fallthrough() {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let int = pool.int();
        let void = pool.void();
        let bool_ty = pool.bool_();
        let name = pool.intern_str("loop_only");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let cond = builder.bool_const(true, bool_ty, span);
        let loop_ = builder.while_loop(cond, &[], void, span);
        let tir = builder.finish(&[loop_]);

        let flow = Flow::build(&tir, &pool);
        assert!(!flow.has_implicit_fallthrough());
        assert!(
            flow.forward_order()
                .any(|block| matches!(flow.term(block), Terminator::Backedge { .. }))
        );
        assert!(
            !analyze_diags(tir, &pool)
                .iter()
                .any(|diag| diag.code == ryo_core::diag::DiagCode::MissingReturn)
        );
    }

    #[test]
    fn flow_break_without_trailing_return_reports_missing_return() {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let int = pool.int();
        let void = pool.void();
        let never = pool.never();
        let bool_ty = pool.bool_();
        let name = pool.intern_str("break_only");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let cond = builder.bool_const(true, bool_ty, span);
        let break_ = builder.break_stmt(never, span);
        let loop_ = builder.while_loop(cond, &[break_], void, span);
        let tir = builder.finish(&[loop_]);

        let flow = Flow::build(&tir, &pool);
        assert!(flow.has_implicit_fallthrough());
        let diags = analyze_diags(tir, &pool);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, ryo_core::diag::DiagCode::MissingReturn);
    }

    #[test]
    fn flow_continue_without_trailing_return_has_no_successful_exit() {
        let mut pool = InternPool::new();
        let span = ryo_core::span::Span::EMPTY;
        let int = pool.int();
        let void = pool.void();
        let never = pool.never();
        let bool_ty = pool.bool_();
        let name = pool.intern_str("continue_only");
        let mut builder = TirBuilder::new(name, vec![], int, span).with_layout_context(&pool);
        let cond = builder.bool_const(true, bool_ty, span);
        let continue_ = builder.continue_stmt(never, span);
        let loop_ = builder.while_loop(cond, &[continue_], void, span);
        let tir = builder.finish(&[loop_]);

        let flow = Flow::build(&tir, &pool);
        assert!(!flow.has_implicit_fallthrough());
        assert!(
            !analyze_diags(tir, &pool)
                .iter()
                .any(|diag| diag.code == ryo_core::diag::DiagCode::MissingReturn)
        );
    }

    #[test]
    fn backend_rejects_nominal_declaration_kind_mismatch() {
        let mut pool = InternPool::new();
        let mut context = CompilationContext::new();
        let local = register_main(&mut context, &mut pool);
        let mut tir = body_with_decl(&context, &mut pool, local);
        let name = tir.name;
        let struct_ty = pool.declare_struct(local, name);
        pool.define_struct(
            struct_ty,
            name,
            &[],
            ryo_core::types::StructFlags::default(),
        );
        tir.return_type = struct_ty;

        let error = require_current_nominal_types(
            &context,
            &pool,
            &tir,
            &mut std::collections::HashSet::new(),
        )
        .expect_err("a function declaration must not back a nominal type");

        assert!(
            error.contains("nominal declaration kind mismatch"),
            "{error}"
        );
    }

    #[test]
    fn backend_rejects_incomplete_nominal_layouts() {
        for kind in [
            ryo_core::declaration::DeclarationKind::Struct,
            ryo_core::declaration::DeclarationKind::Enum,
            ryo_core::declaration::DeclarationKind::Error,
        ] {
            let mut pool = InternPool::new();
            let mut context = CompilationContext::new();
            let local = register_main(&mut context, &mut pool);
            let mut tir = body_with_decl(&context, &mut pool, local);
            let name = tir.name;
            let ty = match kind {
                ryo_core::declaration::DeclarationKind::Struct => pool.declare_struct(local, name),
                ryo_core::declaration::DeclarationKind::Enum => pool.declare_enum(local, name),
                ryo_core::declaration::DeclarationKind::Error => pool.declare_error(local, name),
                _ => unreachable!(),
            };
            tir.return_type = ty;

            let error = require_current_nominal_types(
                &context,
                &pool,
                &tir,
                &mut std::collections::HashSet::new(),
            )
            .expect_err("undefined nominal layouts must not reach backend decoding");

            assert!(
                error.contains("incomplete nominal declaration"),
                "{kind:?}: {error}"
            );
        }
    }
}
