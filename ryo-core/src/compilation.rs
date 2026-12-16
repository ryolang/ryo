use crate::artifact::CompilationContextId;
use crate::declaration::{DeclId, DeclarationError, DeclarationIds, DeclarationTable};
use crate::source::{Source, SourceDb, SourceError, SourceId};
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
pub struct DeclarationContext<'a> {
    sources: &'a SourceDb,
    declarations: &'a mut DeclarationTable,
}

impl DeclarationContext<'_> {
    pub fn sources(&self) -> &SourceDb {
        self.sources
    }

    pub fn declarations(&self) -> &DeclarationTable {
        self.declarations
    }

    pub fn register_declarations(
        &mut self,
        uir: &Uir,
        pool: &InternPool,
    ) -> Result<DeclarationRegistration, DeclarationError> {
        register_declarations(self.sources, self.declarations, uir, pool)
    }

    pub fn register_utf8_error(&mut self) -> Result<DeclId, DeclarationError> {
        self.declarations.register_utf8_error()
    }
}

#[derive(Debug)]
pub struct CompilationContext {
    sources: SourceDb,
    declarations: DeclarationTable,
    pool: InternPool,
}

impl CompilationContext {
    pub fn new() -> Self {
        Self::with_pool(InternPool::new())
    }

    pub fn with_pool(pool: InternPool) -> Self {
        let context_id = CompilationContextId::fresh();
        Self {
            sources: SourceDb::new(context_id),
            declarations: DeclarationTable::new(context_id),
            pool,
        }
    }

    pub fn pool(&self) -> &InternPool {
        &self.pool
    }

    pub fn pool_mut(&mut self) -> &mut InternPool {
        &mut self.pool
    }

    pub fn source_and_pool_mut(
        &mut self,
        source: SourceId,
    ) -> Result<(&Source, &mut InternPool), SourceError> {
        let source = self.sources.get(source)?;
        Ok((source, &mut self.pool))
    }

    pub fn semantic_parts(&mut self) -> (&mut InternPool, DeclarationContext<'_>) {
        (
            &mut self.pool,
            DeclarationContext {
                sources: &self.sources,
                declarations: &mut self.declarations,
            },
        )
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
    ) -> Result<DeclarationRegistration, DeclarationError> {
        register_declarations(&self.sources, &mut self.declarations, uir, &self.pool)
    }

    pub fn register_utf8_error(&mut self) -> Result<DeclId, DeclarationError> {
        self.declarations.register_utf8_error()
    }
}

fn register_declarations(
    sources: &SourceDb,
    declarations: &mut DeclarationTable,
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
            sources
                .get(span.source)
                .map_err(DeclarationError::InvalidSource)?;
        }
    }
    let ids = declarations.register_declarations(uir, pool)?;
    Ok(DeclarationRegistration { ids, body_map })
}

impl Default for CompilationContext {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
