use crate::artifact::CompilationContextId;
use crate::declaration::{DeclId, DeclarationError, DeclarationIds, DeclarationTable};
use crate::source::{SourceDb, SourceError, SourceId};
use crate::types::InternPool;
use crate::uir::{Uir, UirBodyMap};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarationRegistration {
    pub ids: DeclarationIds,
    pub body_map: UirBodyMap,
}

impl std::ops::Deref for DeclarationRegistration {
    type Target = DeclarationIds;

    fn deref(&self) -> &Self::Target {
        &self.ids
    }
}

#[derive(Debug)]
pub struct CompilationContext {
    sources: SourceDb,
    declarations: DeclarationTable,
}

impl CompilationContext {
    pub fn new() -> Self {
        let context_id = CompilationContextId::fresh();
        Self {
            sources: SourceDb::new(context_id),
            declarations: DeclarationTable::new(context_id),
        }
    }

    pub fn register_source(&mut self, name: PathBuf, text: String) -> SourceId {
        self.sources.register(name, text)
    }

    pub fn replace_source(
        &mut self,
        previous: SourceId,
        text: String,
    ) -> Result<SourceId, SourceError> {
        self.sources.replace(previous, text)
    }

    pub fn sources(&self) -> &SourceDb {
        &self.sources
    }

    pub fn declarations(&self) -> &DeclarationTable {
        &self.declarations
    }

    pub fn register_declarations(
        &mut self,
        uir: &Uir,
        pool: &InternPool,
    ) -> Result<DeclarationRegistration, DeclarationError> {
        let body_map = uir
            .compute_body_map()
            .map_err(DeclarationError::InvalidUir)?;
        uir.require_layout(pool)
            .map_err(|_| DeclarationError::InvalidLayout)?;
        uir.require_valid_type_expr_names(pool)
            .map_err(DeclarationError::InvalidUir)?;
        let spans = uir
            .func_bodies
            .iter()
            .map(|decl| decl.span)
            .chain(uir.struct_decls.iter().map(|decl| decl.span))
            .chain(uir.enum_decls.iter().map(|decl| decl.span))
            .chain(uir.error_decls.iter().map(|decl| decl.span))
            .chain(uir.error_families.iter().map(|decl| decl.span));
        for span in spans {
            if span.source != SourceId::NONE {
                self.sources
                    .get(span.source)
                    .map_err(DeclarationError::InvalidSource)?;
            }
        }
        let ids = self.declarations.register_declarations(uir, pool)?;
        Ok(DeclarationRegistration { ids, body_map })
    }

    pub fn register_utf8_error(&mut self, _pool: &InternPool) -> Result<DeclId, DeclarationError> {
        self.declarations.register_utf8_error()
    }
}

impl Default for CompilationContext {
    fn default() -> Self {
        Self::new()
    }
}
