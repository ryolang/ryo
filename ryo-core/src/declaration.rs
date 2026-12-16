use crate::artifact::{ArtifactId, CompilationContextId, StampHasher};
use crate::source::{SourceError, SourceId};
use crate::span::Span;
use crate::types::{InternPool, StringId, VariantKind};
use crate::uir::{
    BodyMapError, TypeExprId, Uir, UirEnumVariant, UirErrorMemberLink, UirTypeExprKind,
};
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeclId {
    context: CompilationContextId,
    index: u32,
}

impl DeclId {
    pub const NONE: Self = Self {
        context: CompilationContextId::NONE,
        index: u32::MAX,
    };
    pub const BUILTIN: Self = Self {
        context: CompilationContextId::NONE,
        index: u32::MAX - 1,
    };

    pub const fn synthetic(index: u32) -> Self {
        assert!(
            index != Self::NONE.index && index != Self::BUILTIN.index,
            "synthetic declaration index is reserved"
        );
        Self {
            context: CompilationContextId::NONE,
            index,
        }
    }

    pub fn index(self) -> usize {
        self.index as usize
    }

    pub(crate) const fn raw_parts(self) -> (u32, u32) {
        (self.context.raw(), self.index)
    }

    pub(crate) const fn from_raw_parts(context: u32, index: u32) -> Self {
        Self {
            context: CompilationContextId::from_raw(context),
            index,
        }
    }
}

impl std::fmt::Debug for DeclId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if *self == Self::NONE {
            f.write_str("DeclId::NONE")
        } else {
            write!(f, "DeclId({})", self.index)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeclarationKind {
    Function,
    Struct,
    Enum,
    Error,
    ErrorFamily,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub id: DeclId,
    pub kind: DeclarationKind,
    pub(crate) name: Option<StringId>,
    /// Per-kind slot from the registration that first allocated this ID.
    /// Current UIR slots live in each registration's per-kind ID arrays.
    pub uir_index: Option<usize>,
    pub span: Span,
    metadata_fingerprint: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeclarationIds {
    pub functions: Vec<DeclId>,
    pub structs: Vec<DeclId>,
    pub enums: Vec<DeclId>,
    pub errors: Vec<DeclId>,
    pub error_families: Vec<DeclId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclarationError {
    WrongContext {
        expected: CompilationContextId,
        actual: CompilationContextId,
    },
    WrongKind {
        expected: DeclarationKind,
        actual: DeclarationKind,
    },
    UnknownDeclaration(DeclId),
    ConflictingRegistration {
        kind: DeclarationKind,
        uir_index: usize,
    },
    InvalidSource(SourceError),
    InvalidName {
        kind: DeclarationKind,
        uir_index: usize,
    },
    InvalidTypeExpression {
        kind: DeclarationKind,
        uir_index: usize,
    },
    InvalidFamilyLink {
        kind: DeclarationKind,
        uir_index: usize,
    },
    InvalidUir(BodyMapError),
    InvalidLayout,
    NameArenaExhausted,
}

impl std::fmt::Display for DeclarationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeclarationError::WrongContext { .. } => {
                f.write_str("declaration belongs to a different compilation context")
            }
            DeclarationError::WrongKind { expected, actual } => {
                write!(f, "declaration kind is {actual:?}, expected {expected:?}")
            }
            DeclarationError::UnknownDeclaration(_) => {
                f.write_str("declaration is not registered or is the NONE sentinel")
            }
            DeclarationError::ConflictingRegistration { kind, uir_index } => {
                write!(
                    f,
                    "conflicting registration for {kind:?} declaration {uir_index}"
                )
            }
            DeclarationError::InvalidSource(error) => {
                write!(f, "declaration source is invalid: {error}")
            }
            DeclarationError::InvalidName { kind, uir_index } => {
                write!(
                    f,
                    "declaration name for {kind:?} declaration {uir_index} is invalid"
                )
            }
            DeclarationError::InvalidUir(error) => write!(f, "invalid UIR: {error}"),
            DeclarationError::InvalidTypeExpression { kind, uir_index } => {
                write!(
                    f,
                    "invalid type expression for {kind:?} declaration {uir_index}"
                )
            }
            DeclarationError::InvalidFamilyLink { kind, uir_index } => {
                write!(
                    f,
                    "invalid error-family link for {kind:?} declaration {uir_index}"
                )
            }
            DeclarationError::InvalidLayout => {
                f.write_str("UIR belongs to a different type and layout context")
            }
            DeclarationError::NameArenaExhausted => f.write_str("declaration name arena exhausted"),
        }
    }
}

impl DeclarationError {
    fn with_kind(self, kind: DeclarationKind) -> Self {
        match self {
            Self::InvalidName { uir_index, .. } => Self::InvalidName { kind, uir_index },
            Self::InvalidTypeExpression { uir_index, .. } => {
                Self::InvalidTypeExpression { kind, uir_index }
            }
            Self::InvalidFamilyLink { uir_index, .. } => {
                Self::InvalidFamilyLink { kind, uir_index }
            }
            other => other,
        }
    }
}

impl std::error::Error for DeclarationError {}

fn push_name(
    names: &mut Vec<crate::extra::ExtraRange>,
    bytes: &mut Vec<u8>,
    base: usize,
    name: &str,
) -> Result<(), DeclarationError> {
    let offset = base
        .checked_add(bytes.len())
        .and_then(|offset| u32::try_from(offset).ok())
        .ok_or(DeclarationError::NameArenaExhausted)?;
    let len = u32::try_from(name.len()).map_err(|_| DeclarationError::NameArenaExhausted)?;
    bytes.extend_from_slice(name.as_bytes());
    names.push(crate::extra::ExtraRange { offset, len });
    Ok(())
}

fn valid_name(
    pool: &InternPool,
    name: StringId,
    kind: DeclarationKind,
    uir_index: usize,
) -> Result<&str, DeclarationError> {
    if (name.raw() as usize) >= pool.string_count() || !pool.string_is_utf8(name) {
        return Err(DeclarationError::InvalidName { kind, uir_index });
    }
    Ok(pool.str(name))
}

fn hash_name(
    hasher: &mut StampHasher,
    pool: &InternPool,
    name: StringId,
    kind: DeclarationKind,
    uir_index: usize,
) -> Result<(), DeclarationError> {
    valid_name(pool, name, kind, uir_index)?;
    hasher.write_u64(pool.string_hash(name));
    Ok(())
}

fn linked_error_declarations(
    uir: &Uir,
    pool: &InternPool,
) -> Result<Vec<Vec<(usize, UirErrorMemberLink)>>, DeclarationError> {
    for (family_index, family) in uir.error_families.iter().enumerate() {
        if family.member_names.len() != family.members.len() {
            return Err(DeclarationError::InvalidFamilyLink {
                kind: DeclarationKind::ErrorFamily,
                uir_index: family_index,
            });
        }
        let root = valid_name(
            pool,
            family.name,
            DeclarationKind::ErrorFamily,
            family_index,
        )?;
        for (&short, &qualified) in family.member_names.iter().zip(&family.members) {
            let short = valid_name(pool, short, DeclarationKind::ErrorFamily, family_index)?;
            let qualified =
                valid_name(pool, qualified, DeclarationKind::ErrorFamily, family_index)?;
            if qualified
                .strip_prefix(root)
                .and_then(|remainder| remainder.strip_prefix('.'))
                != Some(short)
            {
                return Err(DeclarationError::InvalidFamilyLink {
                    kind: DeclarationKind::ErrorFamily,
                    uir_index: family_index,
                });
            }
        }
    }
    let mut linked = vec![Vec::new(); uir.error_families.len()];
    let mut claimed_slots = uir
        .error_families
        .iter()
        .map(|family| vec![false; family.members.len()])
        .collect::<Vec<_>>();
    for (error_index, error) in uir.error_decls.iter().enumerate() {
        let Some(link) = error.family else {
            continue;
        };
        let family = uir.error_families.get(link.family as usize).ok_or(
            DeclarationError::InvalidFamilyLink {
                kind: DeclarationKind::Error,
                uir_index: error_index,
            },
        )?;
        let member = link.member as usize;
        let Some(&qualified) = family.members.get(member) else {
            return Err(DeclarationError::InvalidFamilyLink {
                kind: DeclarationKind::Error,
                uir_index: error_index,
            });
        };
        let error_name = valid_name(pool, error.name, DeclarationKind::Error, error_index)?;
        if pool.str(qualified) != error_name {
            return Err(DeclarationError::InvalidFamilyLink {
                kind: DeclarationKind::Error,
                uir_index: error_index,
            });
        }
        let claimed = &mut claimed_slots[link.family as usize][member];
        if *claimed {
            return Err(DeclarationError::InvalidFamilyLink {
                kind: DeclarationKind::Error,
                uir_index: error_index,
            });
        }
        *claimed = true;
        linked[link.family as usize].push((error_index, link));
    }
    for (family_index, family) in uir.error_families.iter().enumerate() {
        if linked[family_index].len() != family.members.len() {
            return Err(DeclarationError::InvalidFamilyLink {
                kind: DeclarationKind::ErrorFamily,
                uir_index: family_index,
            });
        }
    }
    for links in &mut linked {
        links.sort_unstable_by_key(|&(_, link)| link.member);
    }
    Ok(linked)
}

struct TypeExprFingerprintCache {
    values: Vec<Option<u64>>,
    scheduled: Vec<bool>,
    work: Vec<(TypeExprId, bool)>,
}

impl TypeExprFingerprintCache {
    fn new(uir: &Uir) -> Self {
        Self {
            values: vec![None; uir.type_exprs.len()],
            scheduled: vec![false; uir.type_exprs.len()],
            work: Vec::new(),
        }
    }

    fn fingerprint(
        &mut self,
        uir: &Uir,
        pool: &InternPool,
        root: TypeExprId,
        kind: DeclarationKind,
        uir_index: usize,
    ) -> Result<u64, DeclarationError> {
        if let Some(hash) = self.values.get(root.index()).and_then(|hash| *hash) {
            return Ok(hash);
        }
        self.work.clear();
        self.work.push((root, false));
        while let Some((id, finish)) = self.work.pop() {
            if self.values[id.index()].is_some() {
                continue;
            }
            if finish {
                let hash = self.finish_node(uir, pool, id, kind, uir_index)?;
                self.values[id.index()] = Some(hash);
                continue;
            }
            if self.scheduled[id.index()] {
                continue;
            }
            self.scheduled[id.index()] = true;
            self.work.push((id, true));
            match uir.type_expr(id).kind {
                UirTypeExprKind::Name { .. } => {}
                UirTypeExprKind::Anon { fields } => {
                    self.work.extend(
                        uir.type_field_list(fields)
                            .iter()
                            .rev()
                            .map(|&(_, type_expr)| (type_expr, false)),
                    );
                }
                UirTypeExprKind::Positional(list) => {
                    self.work.extend(
                        uir.type_expr_list(list)
                            .iter()
                            .rev()
                            .map(|&type_expr| (type_expr, false)),
                    );
                }
                UirTypeExprKind::ErrorUnion {
                    error_set,
                    success,
                    inferred: _,
                } => {
                    self.work.push((success, false));
                    self.work.extend(
                        uir.type_expr_list(error_set)
                            .iter()
                            .rev()
                            .map(|&type_expr| (type_expr, false)),
                    );
                }
            }
        }
        self.values[root.index()].ok_or(DeclarationError::InvalidTypeExpression { kind, uir_index })
    }

    fn finish_node(
        &self,
        uir: &Uir,
        pool: &InternPool,
        id: TypeExprId,
        kind: DeclarationKind,
        uir_index: usize,
    ) -> Result<u64, DeclarationError> {
        let mut hasher = StampHasher::default();
        match uir.type_expr(id).kind {
            UirTypeExprKind::Name { name, is_view } => {
                hasher.write_u32(0);
                hasher.write_u8(u8::from(is_view));
                hash_name(&mut hasher, pool, name, kind, uir_index)?;
            }
            UirTypeExprKind::Anon { fields } => {
                let fields = uir.type_field_list(fields);
                hasher.write_u32(1);
                hasher.write_usize(fields.len());
                for &(name, child) in fields {
                    hash_name(&mut hasher, pool, name, kind, uir_index)?;
                    hasher.write_u64(
                        self.values[child.index()]
                            .ok_or(DeclarationError::InvalidTypeExpression { kind, uir_index })?,
                    );
                }
            }
            UirTypeExprKind::Positional(list) => {
                let elements = uir.type_expr_list(list);
                hasher.write_u32(2);
                hasher.write_usize(elements.len());
                for child in elements {
                    hasher.write_u64(
                        self.values[child.index()]
                            .ok_or(DeclarationError::InvalidTypeExpression { kind, uir_index })?,
                    );
                }
            }
            UirTypeExprKind::ErrorUnion {
                error_set,
                success,
                inferred,
            } => {
                let elements = uir.type_expr_list(error_set);
                hasher.write_u32(3);
                hasher.write_u8(u8::from(inferred));
                hasher.write_usize(elements.len());
                for child in elements {
                    hasher.write_u64(
                        self.values[child.index()]
                            .ok_or(DeclarationError::InvalidTypeExpression { kind, uir_index })?,
                    );
                }
                hasher.write_u64(
                    self.values[success.index()]
                        .ok_or(DeclarationError::InvalidTypeExpression { kind, uir_index })?,
                );
            }
        }
        Ok(hasher.finish())
    }
}

fn hash_type_expr(
    hasher: &mut StampHasher,
    uir: &Uir,
    pool: &InternPool,
    root: TypeExprId,
    kind: DeclarationKind,
    uir_index: usize,
    cache: &mut Option<TypeExprFingerprintCache>,
) -> Result<(), DeclarationError> {
    let cache = cache.get_or_insert_with(|| TypeExprFingerprintCache::new(uir));
    let hash = cache.fingerprint(uir, pool, root, kind, uir_index)?;
    hasher.write_u64(hash);
    Ok(())
}

fn hash_variant(
    hasher: &mut StampHasher,
    uir: &Uir,
    pool: &InternPool,
    variant: &UirEnumVariant,
    kind: DeclarationKind,
    uir_index: usize,
    cache: &mut Option<TypeExprFingerprintCache>,
) -> Result<(), DeclarationError> {
    hash_name(hasher, pool, variant.name, kind, uir_index)?;
    hasher.write_u8(match variant.kind {
        VariantKind::Unit => 0,
        VariantKind::Tuple => 1,
        VariantKind::Named => 2,
    });
    hasher.write_usize(variant.fields.len());
    for field in &variant.fields {
        hash_name(hasher, pool, field.name, kind, uir_index)?;
        hash_type_expr(hasher, uir, pool, field.type_expr, kind, uir_index, cache)?;
    }
    Ok(())
}

fn nominal_fingerprint(
    uir: &Uir,
    pool: &InternPool,
    kind: DeclarationKind,
    index: usize,
    cache: &mut Option<TypeExprFingerprintCache>,
    linked_errors: &[Vec<(usize, UirErrorMemberLink)>],
) -> Result<u64, DeclarationError> {
    nominal_fingerprint_inner(uir, pool, kind, index, cache, linked_errors)
        .map_err(|error| error.with_kind(kind))
}

fn nominal_fingerprint_inner(
    uir: &Uir,
    pool: &InternPool,
    kind: DeclarationKind,
    index: usize,
    cache: &mut Option<TypeExprFingerprintCache>,
    linked_errors: &[Vec<(usize, UirErrorMemberLink)>],
) -> Result<u64, DeclarationError> {
    let mut hasher = StampHasher::default();
    hasher.write_u32(match kind {
        DeclarationKind::Struct => 1,
        DeclarationKind::Enum => 2,
        DeclarationKind::Error => 3,
        DeclarationKind::ErrorFamily => 4,
        DeclarationKind::Function => unreachable!("functions have no nominal fingerprint"),
    });
    match kind {
        DeclarationKind::Struct => {
            let decl = &uir.struct_decls[index];
            hasher.write_u8(u8::from(decl.attrs.derive_eq));
            hasher.write_u8(u8::from(decl.attrs.repr_c));
            hasher.write_usize(decl.fields.len());
            for field in &decl.fields {
                hash_name(&mut hasher, pool, field.name, kind, index)?;
                hash_type_expr(&mut hasher, uir, pool, field.type_expr, kind, index, cache)?;
            }
        }
        DeclarationKind::Enum => {
            let decl = &uir.enum_decls[index];
            hasher.write_u8(u8::from(decl.attrs.derive_eq));
            hasher.write_usize(decl.variants.len());
            for variant in &decl.variants {
                hash_variant(&mut hasher, uir, pool, variant, kind, index, cache)?;
            }
        }
        DeclarationKind::Error => {
            let decl = &uir.error_decls[index];
            if let Some(link) = decl.family {
                hasher.write_u8(1);
                hasher.write_u32(link.member);
            } else {
                hasher.write_u8(0);
            }
            hash_variant(&mut hasher, uir, pool, &decl.payload, kind, index, cache)?;
        }
        DeclarationKind::ErrorFamily => {
            let decl = &uir.error_families[index];
            hasher.write_u8(match decl.visibility {
                crate::ast::DeclVisibility::Module => 0,
                crate::ast::DeclVisibility::Public => 1,
                crate::ast::DeclVisibility::Package => 2,
            });
            hasher.write_usize(decl.member_names.len());
            hasher.write_usize(decl.members.len());
            for &short in &decl.member_names {
                valid_name(pool, short, kind, index)?;
            }
            for &qualified in &decl.members {
                valid_name(pool, qualified, kind, index)?;
            }
            let linked = &linked_errors[index];
            for &(error_index, link) in linked {
                std::hash::Hash::hash(
                    &DeclarationTable::key(
                        uir,
                        DeclarationKind::Error,
                        error_index,
                        uir.error_decls[error_index].span,
                    ),
                    &mut hasher,
                );
                hasher.write_u32(link.member);
                hasher.write_u8(1);
            }
            hasher.write_usize(linked.len());
            for &short in &decl.member_names {
                hash_name(&mut hasher, pool, short, kind, index)?;
            }
            for &qualified in &decl.members {
                hash_name(&mut hasher, pool, qualified, kind, index)?;
            }
        }
        DeclarationKind::Function => unreachable!(),
    }
    Ok(hasher.finish())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum IntrinsicDecl {
    Utf8Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RegistrationKey {
    Sourced {
        kind: DeclarationKind,
        span: Span,
    },
    SourceLess {
        kind: DeclarationKind,
        uir: ArtifactId,
        uir_index: usize,
    },
    Intrinsic(IntrinsicDecl),
}

#[derive(Debug)]
pub struct DeclarationTable {
    context: CompilationContextId,
    declarations: Vec<Declaration>,
    names: Vec<crate::extra::ExtraRange>,
    name_bytes: Vec<u8>,
    by_registration_key: HashMap<RegistrationKey, DeclId>,
}

struct RegistrationBatch {
    declaration_count: usize,
    name_count: usize,
    name_byte_count: usize,
    seen: HashSet<RegistrationKey>,
    mappings: HashMap<RegistrationKey, DeclId>,
}

impl RegistrationBatch {
    fn new(table: &DeclarationTable, capacity: usize) -> Self {
        Self {
            declaration_count: table.declarations.len(),
            name_count: table.names.len(),
            name_byte_count: table.name_bytes.len(),
            seen: HashSet::with_capacity(capacity),
            mappings: HashMap::with_capacity(capacity),
        }
    }

    fn commit(self, table: &mut DeclarationTable) {
        for (key, id) in self.mappings {
            table.by_registration_key.insert(key, id);
        }
    }

    fn rollback(self, table: &mut DeclarationTable) {
        table.declarations.truncate(self.declaration_count);
        table.names.truncate(self.name_count);
        table.name_bytes.truncate(self.name_byte_count);
    }
}

impl DeclarationTable {
    pub(crate) fn new(context: CompilationContextId) -> Self {
        Self {
            context,
            declarations: Vec::new(),
            names: Vec::new(),
            name_bytes: Vec::new(),
            by_registration_key: HashMap::new(),
        }
    }

    fn key(uir: &Uir, kind: DeclarationKind, uir_index: usize, span: Span) -> RegistrationKey {
        if span.source == SourceId::NONE {
            RegistrationKey::SourceLess {
                kind,
                uir: uir.identity(),
                uir_index,
            }
        } else {
            RegistrationKey::Sourced { kind, span }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stage(
        &mut self,
        batch: &mut RegistrationBatch,
        key: RegistrationKey,
        kind: DeclarationKind,
        source_name: Option<StringId>,
        name: &str,
        uir_index: Option<usize>,
        span: Span,
        metadata_fingerprint: u64,
    ) -> Result<DeclId, DeclarationError> {
        if !batch.seen.insert(key) {
            return Err(DeclarationError::ConflictingRegistration {
                kind,
                uir_index: uir_index.unwrap_or(0),
            });
        }
        let existing = self.by_registration_key.get(&key).copied();
        if let Some(existing) = existing {
            let declaration = &self.declarations[existing.index()];
            let registered_name = &self.name_bytes[self.names[existing.index()].as_range()];
            if declaration.kind == kind
                && declaration.span == span
                && declaration.metadata_fingerprint == metadata_fingerprint
                && registered_name == name.as_bytes()
            {
                return Ok(existing);
            }
            return Err(DeclarationError::ConflictingRegistration {
                kind,
                uir_index: uir_index.unwrap_or(0),
            });
        }
        let id = DeclId {
            context: self.context,
            index: u32::try_from(self.declarations.len())
                .expect("declaration index space exhausted"),
        };
        push_name(&mut self.names, &mut self.name_bytes, 0, name)?;
        self.declarations.push(Declaration {
            id,
            kind,
            name: source_name,
            uir_index,
            span,
            metadata_fingerprint,
        });
        let previous = batch.mappings.insert(key, id);
        debug_assert!(previous.is_none());
        Ok(id)
    }

    pub(crate) fn register_declarations(
        &mut self,
        uir: &Uir,
        pool: &InternPool,
    ) -> Result<DeclarationIds, DeclarationError> {
        let linked_errors = linked_error_declarations(uir, pool)?;
        for (index, body) in uir.func_bodies.iter().enumerate() {
            valid_name(pool, body.name, DeclarationKind::Function, index)?;
        }
        let nominal_count = uir.struct_decls.len()
            + uir.enum_decls.len()
            + uir.error_decls.len()
            + uir.error_families.len();
        let declaration_count = uir.func_bodies.len() + nominal_count;
        let is_new = |kind, index, span| {
            !self
                .by_registration_key
                .contains_key(&Self::key(uir, kind, index, span))
        };
        let new_declaration_count = if self.declarations.is_empty() {
            declaration_count
        } else {
            uir.func_bodies
                .iter()
                .enumerate()
                .filter(|&(index, body)| is_new(DeclarationKind::Function, index, body.span))
                .count()
                + uir
                    .struct_decls
                    .iter()
                    .enumerate()
                    .filter(|&(index, decl)| is_new(DeclarationKind::Struct, index, decl.span))
                    .count()
                + uir
                    .enum_decls
                    .iter()
                    .enumerate()
                    .filter(|&(index, decl)| is_new(DeclarationKind::Enum, index, decl.span))
                    .count()
                + uir
                    .error_decls
                    .iter()
                    .enumerate()
                    .filter(|&(index, decl)| is_new(DeclarationKind::Error, index, decl.span))
                    .count()
                + uir
                    .error_families
                    .iter()
                    .enumerate()
                    .filter(|&(index, decl)| is_new(DeclarationKind::ErrorFamily, index, decl.span))
                    .count()
        };
        let mut order = Vec::with_capacity(nominal_count);
        for (index, decl) in uir.struct_decls.iter().enumerate() {
            order.push((decl.source_index, DeclarationKind::Struct, index));
        }
        for (index, decl) in uir.enum_decls.iter().enumerate() {
            order.push((decl.source_index, DeclarationKind::Enum, index));
        }
        for (index, decl) in uir.error_families.iter().enumerate() {
            order.push((decl.source_index, DeclarationKind::ErrorFamily, index));
        }
        for (index, decl) in uir.error_decls.iter().enumerate() {
            order.push((decl.source_index, DeclarationKind::Error, index));
        }
        order.sort_by_key(|&(source_index, _, _)| source_index);
        for &(_, kind, index) in &order {
            valid_name(pool, name_id_for_kind(uir, kind, index), kind, index)?;
        }
        self.declarations.reserve(new_declaration_count);
        self.names.reserve(new_declaration_count);
        self.name_bytes
            .reserve(new_declaration_count.saturating_mul(16));
        self.by_registration_key.reserve(new_declaration_count);
        let mut batch = RegistrationBatch::new(self, new_declaration_count);
        let result = (|| {
            let mut ids = DeclarationIds {
                functions: vec![DeclId::NONE; uir.func_bodies.len()],
                structs: vec![DeclId::NONE; uir.struct_decls.len()],
                enums: vec![DeclId::NONE; uir.enum_decls.len()],
                errors: vec![DeclId::NONE; uir.error_decls.len()],
                error_families: vec![DeclId::NONE; uir.error_families.len()],
            };
            for (index, body) in uir.func_bodies.iter().enumerate() {
                let name = valid_name(pool, body.name, DeclarationKind::Function, index)?;
                let id = self.stage(
                    &mut batch,
                    Self::key(uir, DeclarationKind::Function, index, body.span),
                    DeclarationKind::Function,
                    Some(body.name),
                    name,
                    Some(index),
                    body.span,
                    0,
                )?;
                ids.functions[index] = id;
            }

            let mut cache = None;
            for (_, kind, index) in order {
                let (name, span) = match kind {
                    DeclarationKind::Struct => {
                        let decl = &uir.struct_decls[index];
                        (decl.name, decl.span)
                    }
                    DeclarationKind::Enum => {
                        let decl = &uir.enum_decls[index];
                        (decl.name, decl.span)
                    }
                    DeclarationKind::Error => {
                        let decl = &uir.error_decls[index];
                        (decl.name, decl.span)
                    }
                    DeclarationKind::ErrorFamily => {
                        let decl = &uir.error_families[index];
                        (decl.name, decl.span)
                    }
                    DeclarationKind::Function => unreachable!(),
                };
                let name = valid_name(pool, name, kind, index)?;
                let fingerprint =
                    nominal_fingerprint(uir, pool, kind, index, &mut cache, &linked_errors)?;
                let id = self.stage(
                    &mut batch,
                    Self::key(uir, kind, index, span),
                    kind,
                    Some(name_id_for_kind(uir, kind, index)),
                    name,
                    Some(index),
                    span,
                    fingerprint,
                )?;
                match kind {
                    DeclarationKind::Struct => ids.structs[index] = id,
                    DeclarationKind::Enum => ids.enums[index] = id,
                    DeclarationKind::Error => ids.errors[index] = id,
                    DeclarationKind::ErrorFamily => ids.error_families[index] = id,
                    DeclarationKind::Function => unreachable!(),
                }
            }
            Ok(ids)
        })();
        match result {
            Ok(ids) => {
                batch.commit(self);
                Ok(ids)
            }
            Err(error) => {
                batch.rollback(self);
                Err(error)
            }
        }
    }

    pub(crate) fn register_utf8_error(&mut self) -> Result<DeclId, DeclarationError> {
        let mut batch = RegistrationBatch::new(self, 1);
        let result = self.stage(
            &mut batch,
            RegistrationKey::Intrinsic(IntrinsicDecl::Utf8Error),
            DeclarationKind::Error,
            None,
            "Utf8Error",
            None,
            Span::EMPTY,
            0,
        );
        match result {
            Ok(id) => {
                batch.commit(self);
                Ok(id)
            }
            Err(error) => {
                batch.rollback(self);
                Err(error)
            }
        }
    }

    pub fn len(&self) -> usize {
        self.declarations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    pub fn get(&self, id: DeclId) -> Result<&Declaration, DeclarationError> {
        if id.context != self.context {
            return Err(DeclarationError::WrongContext {
                expected: self.context,
                actual: id.context,
            });
        }
        self.declarations
            .get(id.index())
            .filter(|declaration| declaration.id == id)
            .ok_or(DeclarationError::UnknownDeclaration(id))
    }

    pub fn function(&self, id: DeclId) -> Result<&Declaration, DeclarationError> {
        let declaration = self.get(id)?;
        if declaration.kind != DeclarationKind::Function {
            return Err(DeclarationError::WrongKind {
                expected: DeclarationKind::Function,
                actual: declaration.kind,
            });
        }
        Ok(declaration)
    }

    pub fn name(&self, id: DeclId) -> Result<&str, DeclarationError> {
        self.get(id)?;
        let range = self.names[id.index()].as_range();
        Ok(std::str::from_utf8(&self.name_bytes[range])
            .expect("declaration names are validated UTF-8"))
    }
}

fn name_id_for_kind(uir: &Uir, kind: DeclarationKind, index: usize) -> StringId {
    match kind {
        DeclarationKind::Struct => uir.struct_decls[index].name,
        DeclarationKind::Enum => uir.enum_decls[index].name,
        DeclarationKind::Error => uir.error_decls[index].name,
        DeclarationKind::ErrorFamily => uir.error_families[index].name,
        DeclarationKind::Function => uir.func_bodies[index].name,
    }
}

#[cfg(test)]
mod registration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compilation::CompilationContext;
    use crate::extra::ExtraRange;
    use crate::span::Span;
    use crate::types::InternPool;
    use crate::uir::{FuncBody, Uir};
    use std::path::PathBuf;

    fn function(pool: &mut InternPool, name: &str, source: SourceId, start: usize) -> FuncBody {
        FuncBody {
            name: pool.intern_str(name),
            params: vec![],
            return_type: None,
            body: ExtraRange { offset: 0, len: 0 },
            span: Span::in_source(source, start, start + 4),
        }
    }

    fn register_declarations(
        context: &mut CompilationContext,
        uir: &Uir,
        pool: &InternPool,
    ) -> Result<crate::compilation::DeclarationRegistration, DeclarationError> {
        let (_owned_pool, mut declarations) = context.semantic_parts();
        declarations.register_declarations(uir, pool)
    }

    fn register_functions(
        context: &mut CompilationContext,
        uir: &Uir,
        pool: &InternPool,
    ) -> Result<Vec<DeclId>, DeclarationError> {
        register_declarations(context, uir, pool).map(|registration| registration.ids.functions)
    }

    trait FunctionRegistration {
        fn register_functions(
            &mut self,
            uir: &Uir,
            pool: &InternPool,
        ) -> Result<Vec<DeclId>, DeclarationError>;
    }

    impl FunctionRegistration for CompilationContext {
        fn register_functions(
            &mut self,
            uir: &Uir,
            pool: &InternPool,
        ) -> Result<Vec<DeclId>, DeclarationError> {
            register_functions(self, uir, pool)
        }
    }

    #[test]
    fn allocation_is_source_ordered_unique_and_preserves_spans() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut pool = InternPool::new();
        let mut uir = Uir::new().with_layout_context(&pool);
        uir.func_bodies
            .push(function(&mut pool, "main", source, 10));
        uir.func_bodies
            .push(function(&mut pool, "main", source, 20));

        let ids = register_functions(&mut context, &uir, &pool).unwrap();

        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].index(), 0);
        assert_eq!(ids[1].index(), 1);
        assert_ne!(ids[0], ids[1]);
        let first = context.declarations().get(ids[0]).unwrap();
        assert_eq!(first.name, Some(pool.intern_str("main")));
        assert_eq!(first.uir_index, Some(0));
        assert_eq!(first.span, Span::in_source(source, 10, 14));
        assert_eq!(
            context.declarations().get(ids[1]).unwrap().span,
            Span::in_source(source, 20, 24)
        );
        assert_eq!(format!("{:?}", ids[0]), "DeclId(0)");
    }

    #[test]
    fn identical_registration_is_idempotent() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut pool = InternPool::new();
        let mut uir = Uir::new().with_layout_context(&pool);
        uir.func_bodies
            .push(function(&mut pool, "main", source, 10));
        let first = register_functions(&mut context, &uir, &pool).unwrap();
        let capacities = (
            context.declarations().declarations.capacity(),
            context.declarations().names.capacity(),
            context.declarations().name_bytes.capacity(),
            context.declarations().by_registration_key.capacity(),
        );

        let second = register_functions(&mut context, &uir, &pool).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            capacities,
            (
                context.declarations().declarations.capacity(),
                context.declarations().names.capacity(),
                context.declarations().name_bytes.capacity(),
                context.declarations().by_registration_key.capacity(),
            )
        );
    }

    #[test]
    fn sourceless_registration_distinguishes_uirs_and_replays_identity() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let make_uir = |pool: &mut InternPool| {
            let mut uir = Uir::new().with_layout_context(pool);
            uir.func_bodies.push(FuncBody {
                name: pool.intern_str("main"),
                params: vec![],
                return_type: None,
                body: ExtraRange { offset: 0, len: 0 },
                span: Span::EMPTY,
            });
            uir
        };
        let first_uir = make_uir(&mut pool);
        let second_uir = make_uir(&mut pool);

        let first = register_functions(&mut context, &first_uir, &pool).unwrap();
        let second = register_functions(&mut context, &second_uir, &pool).unwrap();

        assert_ne!(first[0], second[0]);
        assert_eq!(
            register_functions(&mut context, &first_uir, &pool).unwrap(),
            first
        );
    }

    #[test]
    fn identical_registration_accepts_different_pool_name_ids() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut first_pool = InternPool::new();
        let mut first_uir = Uir::new().with_layout_context(&first_pool);
        first_uir
            .func_bodies
            .push(function(&mut first_pool, "main", source, 10));
        let first = register_functions(&mut context, &first_uir, &first_pool).unwrap();
        let mut second_pool = InternPool::new();
        second_pool.intern_str("padding");
        let mut second_uir = Uir::new().with_layout_context(&second_pool);
        second_uir
            .func_bodies
            .push(function(&mut second_pool, "main", source, 10));
        assert_ne!(
            first_uir.func_bodies[0].name,
            second_uir.func_bodies[0].name
        );

        let second = context
            .register_functions(&second_uir, &second_pool)
            .expect("equal source metadata and name text must be idempotent");
        assert_eq!(first, second);
    }

    #[test]
    fn registration_rejects_foreign_sources_before_mutation() {
        let mut foreign = CompilationContext::new();
        let foreign_source =
            foreign.register_source(PathBuf::from("foreign.ryo"), "fn helper".into());
        let mut context = CompilationContext::new();
        let local_source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut pool = InternPool::new();
        let mut combined = Uir::new().with_layout_context(&pool);
        combined
            .func_bodies
            .push(function(&mut pool, "main", local_source, 10));
        combined
            .func_bodies
            .push(function(&mut pool, "helper", foreign_source, 20));

        let error = context
            .register_functions(&combined, &pool)
            .expect_err("a context must reject another context's source");
        assert!(error.to_string().contains("different compilation context"));

        let mut local = Uir::new().with_layout_context(&pool);
        local
            .func_bodies
            .push(function(&mut pool, "main", local_source, 10));
        let ids = register_functions(&mut context, &local, &pool).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].index(), 0);
        assert_eq!(context.declarations().name(ids[0]).unwrap(), "main");
    }

    #[test]
    fn registration_rejects_uir_from_another_pool() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut producer = InternPool::new();
        let mut supplied = InternPool::new();
        supplied.intern_str("other");
        let mut uir = Uir::new();
        uir.func_bodies
            .push(function(&mut producer, "main", source, 10));
        let uir = uir.with_layout_context(&producer);

        let error = context
            .register_functions(&uir, &supplied)
            .expect_err("UIR must be registered through its producer pool");
        assert!(error.to_string().contains("layout"), "{error}");

        let ids = register_functions(&mut context, &uir, &producer).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(context.declarations().name(ids[0]).unwrap(), "main");
    }

    #[test]
    fn invalid_declaration_names_roll_back() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut other = InternPool::new();
        other.intern_str("padding");
        let foreign_name = other.intern_str("main");
        let mut pool = InternPool::new();
        let mut uir = Uir::new().with_layout_context(&pool);
        uir.func_bodies.push(FuncBody {
            name: foreign_name,
            params: vec![],
            return_type: None,
            body: ExtraRange { offset: 0, len: 0 },
            span: Span::in_source(source, 0, 4),
        });

        let error = context
            .register_functions(&uir, &pool)
            .expect_err("an out-of-range name ID must be rejected");
        assert!(error.to_string().contains("declaration name"));
        uir.func_bodies[0].name = pool.intern_bytes(&[0xff]);
        let error = context
            .register_functions(&uir, &pool)
            .expect_err("a non-UTF-8 declaration name must be rejected");
        assert!(error.to_string().contains("declaration name"));
        let table = context.declarations();
        assert!(table.is_empty());
        assert_eq!(table.declarations.capacity(), 0);
        assert_eq!(table.names.capacity(), 0);
        assert_eq!(table.name_bytes.capacity(), 0);
        assert_eq!(table.by_registration_key.capacity(), 0);

        uir.func_bodies[0].name = pool.intern_str("main");
        let ids = register_functions(&mut context, &uir, &pool).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].index(), 0);
    }

    #[test]
    fn conflicting_registration_rolls_back() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut pool = InternPool::new();
        let mut uir = Uir::new().with_layout_context(&pool);
        uir.func_bodies
            .push(function(&mut pool, "main", source, 10));
        let original_uir = uir.clone();
        let original = register_functions(&mut context, &uir, &pool).unwrap();
        uir.func_bodies[0].name = pool.intern_str("other");

        let result = register_functions(&mut context, &uir, &pool);
        assert!(matches!(
            result,
            Err(DeclarationError::ConflictingRegistration { .. })
        ));
        assert_eq!(
            context.declarations().get(original[0]).unwrap().name,
            Some(pool.intern_str("main"))
        );
        assert_eq!(
            register_functions(&mut context, &original_uir, &pool).unwrap(),
            original
        );
    }

    #[test]
    fn source_revision_allocates_fresh_declarations() {
        let mut context = CompilationContext::new();
        let old_source = context.register_source(PathBuf::from("main.ryo"), "old".into());
        let new_source = context.replace_source(old_source, "new".into()).unwrap();
        let mut pool = InternPool::new();
        let old_uir = {
            let mut uir = Uir::new().with_layout_context(&pool);
            uir.func_bodies
                .push(function(&mut pool, "main", old_source, 10));
            uir
        };
        let old_id = register_functions(&mut context, &old_uir, &pool).unwrap()[0];
        let new_uir = {
            let mut uir = Uir::new().with_layout_context(&pool);
            uir.func_bodies
                .push(function(&mut pool, "main", new_source, 10));
            uir
        };
        let new_id = register_functions(&mut context, &new_uir, &pool).unwrap()[0];

        assert_ne!(old_id, new_id);
        assert_eq!(
            context.declarations().get(old_id).unwrap().span.source,
            old_source
        );
        assert_eq!(
            context.declarations().get(new_id).unwrap().span.source,
            new_source
        );
    }

    #[test]
    fn same_name_in_separate_contexts_is_not_conflated() {
        let mut first = CompilationContext::new();
        let mut second = CompilationContext::new();
        let first_source = first.register_source(PathBuf::from("first.ryo"), "fn same".into());
        let second_source = second.register_source(PathBuf::from("second.ryo"), "fn same".into());
        let mut pool = InternPool::new();
        let first_id = first
            .register_functions(
                &{
                    let mut uir = Uir::new().with_layout_context(&pool);
                    uir.func_bodies
                        .push(function(&mut pool, "same", first_source, 10));
                    uir
                },
                &pool,
            )
            .unwrap()[0];
        let second_id = second
            .register_functions(
                &{
                    let mut uir = Uir::new().with_layout_context(&pool);
                    uir.func_bodies
                        .push(function(&mut pool, "same", second_source, 10));
                    uir
                },
                &pool,
            )
            .unwrap()[0];

        assert_eq!(first_id.index(), second_id.index());
        assert!(second.declarations().get(first_id).is_err());
        assert!(first.declarations().get(second_id).is_err());
        assert_eq!(
            first.declarations().get(first_id).unwrap().name,
            Some(pool.intern_str("same"))
        );
        assert_eq!(
            second.declarations().get(second_id).unwrap().name,
            Some(pool.intern_str("same"))
        );
    }

    #[test]
    fn name_offset_overflow_returns_error_without_mutation() {
        for base in [u32::MAX as usize, usize::MAX] {
            let mut names = Vec::new();
            let mut bytes = vec![b'x'];

            assert_eq!(
                push_name(&mut names, &mut bytes, base, "main"),
                Err(DeclarationError::NameArenaExhausted)
            );
            assert!(names.is_empty());
            assert_eq!(bytes, vec![b'x']);
        }
    }

    #[test]
    fn unknown_and_none_ids_are_rejected() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "fn main".into());
        let mut pool = InternPool::new();
        let mut uir = Uir::new().with_layout_context(&pool);
        uir.func_bodies
            .push(function(&mut pool, "main", source, 10));
        let id = register_functions(&mut context, &uir, &pool).unwrap()[0];
        let unknown = DeclId::from_raw_parts(id.raw_parts().0, 999);

        assert!(matches!(
            context.declarations().get(unknown),
            Err(DeclarationError::UnknownDeclaration(_))
        ));
        assert!(context.declarations().get(DeclId::NONE).is_err());
    }

    #[test]
    fn synthetic_rejects_reserved_call_markers() {
        assert!(std::panic::catch_unwind(|| DeclId::synthetic(u32::MAX)).is_err());
        assert!(std::panic::catch_unwind(|| DeclId::synthetic(u32::MAX - 1)).is_err());
        assert_eq!(DeclId::synthetic(20).index(), 20);
    }

    #[test]
    fn registration_revisits_source_revisions_without_churn() {
        let mut context = CompilationContext::new();
        let old_source = context.register_source(PathBuf::from("main.ryo"), "old".into());
        let new_source = context.replace_source(old_source, "new".into()).unwrap();
        let mut pool = InternPool::new();
        let old_uir = {
            let mut uir = Uir::new().with_layout_context(&pool);
            uir.func_bodies
                .push(function(&mut pool, "main", old_source, 10));
            uir
        };
        let new_uir = {
            let mut uir = Uir::new().with_layout_context(&pool);
            uir.func_bodies
                .push(function(&mut pool, "main", new_source, 10));
            uir
        };
        let old_ids = register_functions(&mut context, &old_uir, &pool).unwrap();
        let new_ids = register_functions(&mut context, &new_uir, &pool).unwrap();

        assert_eq!(
            register_functions(&mut context, &old_uir, &pool).unwrap(),
            old_ids
        );
        assert_eq!(
            register_functions(&mut context, &new_uir, &pool).unwrap(),
            new_ids
        );
    }

    #[test]
    fn conflict_after_new_allocation_rolls_back() {
        let mut context = CompilationContext::new();
        let old_source = context.register_source(PathBuf::from("main.ryo"), "old".into());
        let new_source = context.replace_source(old_source, "new".into()).unwrap();
        let mut pool = InternPool::new();
        let original_uir = {
            let mut uir = Uir::new().with_layout_context(&pool);
            uir.func_bodies
                .push(function(&mut pool, "main", old_source, 10));
            uir.func_bodies
                .push(function(&mut pool, "helper", old_source, 20));
            uir
        };
        let original = register_functions(&mut context, &original_uir, &pool).unwrap();
        let mut conflicting = Uir::new().with_layout_context(&pool);
        conflicting
            .func_bodies
            .push(function(&mut pool, "main", new_source, 10));
        conflicting
            .func_bodies
            .push(function(&mut pool, "other", old_source, 20));

        let table_shape = (
            context.declarations().declarations.len(),
            context.declarations().names.len(),
            context.declarations().name_bytes.len(),
        );
        assert!(matches!(
            register_functions(&mut context, &conflicting, &pool),
            Err(DeclarationError::ConflictingRegistration { uir_index: 1, .. })
        ));
        assert_eq!(
            table_shape,
            (
                context.declarations().declarations.len(),
                context.declarations().names.len(),
                context.declarations().name_bytes.len(),
            )
        );
        let next_unused = DeclId::from_raw_parts(original[0].raw_parts().0, original.len() as u32);
        assert!(matches!(
            context.declarations().get(next_unused),
            Err(DeclarationError::UnknownDeclaration(_))
        ));
        assert_eq!(
            register_functions(&mut context, &original_uir, &pool).unwrap(),
            original
        );

        conflicting.func_bodies[1].name = pool.intern_str("helper");
        let registered = register_functions(&mut context, &conflicting, &pool).unwrap();
        assert_eq!(registered, vec![next_unused, original[1]]);
        assert_eq!(
            context.declarations().get(next_unused).unwrap().name,
            Some(pool.intern_str("main"))
        );
        assert_eq!(
            context.declarations().get(next_unused).unwrap().span.source,
            new_source
        );
    }

    use crate::ast::DeclVisibility;
    use crate::types::VariantKind;
    use crate::uir::{
        UirBuilder, UirEnumDecl, UirEnumField, UirEnumVariant, UirErrorDecl, UirErrorFamilyDecl,
        UirErrorMemberLink, UirStructDecl, UirStructField,
    };

    fn nominal_uir(pool: &mut InternPool, source: SourceId, include_function: bool) -> Uir {
        let span = if source == SourceId::NONE {
            Span::EMPTY
        } else {
            Span::in_source(source, 10, 14)
        };
        let mut builder = UirBuilder::new();
        if include_function {
            builder.add_function(pool.intern_str("main"), vec![], None, &[], span);
        }
        let struct_type = builder.type_name(pool.intern_str("int"), false, span);
        builder.add_struct_decl(UirStructDecl {
            name: pool.intern_str("Point"),
            name_span: span,
            attrs: crate::ast::StructAttrs::default(),
            fields: vec![UirStructField {
                name: pool.intern_str("value"),
                type_expr: struct_type,
                span,
            }],
            span,
            source_index: 1,
        });
        let enum_type = builder.type_name(pool.intern_str("int"), false, span);
        builder.add_enum_decl(UirEnumDecl {
            name: pool.intern_str("Choice"),
            name_span: span,
            attrs: crate::ast::EnumAttrs::default(),
            variants: vec![UirEnumVariant {
                name: pool.intern_str("Value"),
                name_span: span,
                kind: VariantKind::Tuple,
                fields: vec![UirEnumField {
                    name: pool.intern_str("0"),
                    type_expr: enum_type,
                    span,
                }],
                span,
            }],
            span,
            source_index: 2,
        });
        builder.add_error_family_decl(UirErrorFamilyDecl {
            name: pool.intern_str("Family"),
            name_span: span,
            member_names: vec![pool.intern_str("Failed")],
            members: vec![pool.intern_str("Family.Failed")],
            visibility: DeclVisibility::Module,
            span,
            source_index: 3,
        });
        let error_type = builder.type_name(pool.intern_str("int"), false, span);
        builder.add_error_decl(UirErrorDecl {
            name: pool.intern_str("Family.Failed"),
            family: Some(UirErrorMemberLink {
                family: 0,
                member: 0,
            }),
            payload: UirEnumVariant {
                name: pool.intern_str("Family.Failed"),
                name_span: span,
                kind: VariantKind::Tuple,
                fields: vec![UirEnumField {
                    name: pool.intern_str("0"),
                    type_expr: error_type,
                    span,
                }],
                span,
            },
            span,
            source_index: 4,
        });
        builder.finish().with_layout_context(pool)
    }

    #[test]
    fn mixed_declaration_kinds_have_distinct_ids_and_accessors() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
        let mut pool = InternPool::new();
        let uir = nominal_uir(&mut pool, source, true);

        let ids = register_declarations(&mut context, &uir, &pool).unwrap();

        let all = [
            ids.functions[0],
            ids.structs[0],
            ids.enums[0],
            ids.errors[0],
            ids.error_families[0],
        ];
        assert_eq!(
            all.into_iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            5
        );
        assert_eq!(context.declarations().len(), 5);
        assert_eq!(
            context.declarations().get(ids.structs[0]).unwrap().kind,
            DeclarationKind::Struct
        );
        assert_eq!(
            context.declarations().get(ids.enums[0]).unwrap().kind,
            DeclarationKind::Enum
        );
        assert_eq!(
            context.declarations().get(ids.errors[0]).unwrap().kind,
            DeclarationKind::Error
        );
        assert_eq!(
            context
                .declarations()
                .get(ids.error_families[0])
                .unwrap()
                .kind,
            DeclarationKind::ErrorFamily
        );
        assert!(context.declarations().function(ids.structs[0]).is_err());
        assert_eq!(
            context
                .declarations()
                .function(ids.functions[0])
                .unwrap()
                .uir_index,
            Some(0)
        );
    }

    #[test]
    fn sourceless_nominal_registration_distinguishes_uirs_and_replays() {
        let mut context = CompilationContext::new();
        let mut pool = InternPool::new();
        let first_uir = nominal_uir(&mut pool, SourceId::NONE, false);
        let second_uir = nominal_uir(&mut pool, SourceId::NONE, false);

        let first = register_declarations(&mut context, &first_uir, &pool).unwrap();
        let second = register_declarations(&mut context, &second_uir, &pool).unwrap();

        assert_ne!(first.structs[0], second.structs[0]);
        assert_eq!(
            register_declarations(&mut context, &first_uir, &pool).unwrap(),
            first
        );
    }

    #[test]
    fn nominal_replay_accepts_different_pool_name_ids() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
        let mut first_pool = InternPool::new();
        let first_uir = nominal_uir(&mut first_pool, source, true);
        let first = register_declarations(&mut context, &first_uir, &first_pool).unwrap();
        let mut second_pool = InternPool::new();
        second_pool.intern_str("padding");
        let second_uir = nominal_uir(&mut second_pool, source, true);
        assert_ne!(
            first_uir.struct_decls[0].name,
            second_uir.struct_decls[0].name
        );

        let second = register_declarations(&mut context, &second_uir, &second_pool).unwrap();

        assert_eq!(first, second);
    }

    #[test]
    fn nominal_metadata_conflict_rolls_back_entire_batch() {
        let mut context = CompilationContext::new();
        let old_source = context.register_source(PathBuf::from("main.ryo"), "old".into());
        let mut pool = InternPool::new();
        let original_uir = nominal_uir(&mut pool, old_source, true);
        let original = register_declarations(&mut context, &original_uir, &pool).unwrap();
        let new_source = context.replace_source(old_source, "new".into()).unwrap();
        let mut conflicting = nominal_uir(&mut pool, new_source, true);
        conflicting.error_decls[0].span.source = old_source;
        let error_type = conflicting.error_decls[0].payload.fields[0].type_expr;
        conflicting.type_exprs[error_type.index()].kind = crate::uir::UirTypeExprKind::Name {
            name: pool.intern_str("str"),
            is_view: false,
        };
        let table_shape = (
            context.declarations().declarations.len(),
            context.declarations().names.len(),
            context.declarations().name_bytes.len(),
            context.declarations().by_registration_key.len(),
        );

        let result = register_declarations(&mut context, &conflicting, &pool);

        assert!(matches!(
            result,
            Err(DeclarationError::ConflictingRegistration { .. })
        ));
        assert_eq!(
            table_shape,
            (
                context.declarations().declarations.len(),
                context.declarations().names.len(),
                context.declarations().name_bytes.len(),
                context.declarations().by_registration_key.len(),
            )
        );
        let next_unused = DeclId::from_raw_parts(
            original.functions[0].raw_parts().0,
            context.declarations().len() as u32,
        );
        assert!(matches!(
            context.declarations().get(next_unused),
            Err(DeclarationError::UnknownDeclaration(_))
        ));

        conflicting.type_exprs[error_type.index()].kind = crate::uir::UirTypeExprKind::Name {
            name: pool.intern_str("int"),
            is_view: false,
        };
        let registered = register_declarations(&mut context, &conflicting, &pool).unwrap();
        assert_eq!(registered.functions[0], next_unused);
        assert_eq!(registered.errors[0], original.errors[0]);
        assert_eq!(context.declarations().len(), table_shape.0 + 4);
    }

    #[test]
    fn nominal_family_member_list_mutation_conflicts() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "family".into());
        let mut pool = InternPool::new();
        let uir = nominal_uir(&mut pool, source, false);
        register_declarations(&mut context, &uir, &pool).unwrap();
        register_declarations(&mut context, &uir, &pool).unwrap();
        let mut mutated = uir.clone();
        mutated.error_families[0].member_names[0] = pool.intern_str("Other");
        mutated.error_families[0].members[0] = pool.intern_str("Family.Other");
        mutated.error_decls[0].name = pool.intern_str("Family.Other");

        let result = register_declarations(&mut context, &mutated, &pool);

        assert!(matches!(
            result,
            Err(DeclarationError::ConflictingRegistration {
                kind: DeclarationKind::ErrorFamily,
                uir_index: 0
            })
        ));
    }

    fn shared_nested_type_at_depth(pool: &mut InternPool, depth: usize) -> (Uir, TypeExprId) {
        let mut builder = UirBuilder::new();
        let int = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
        let mut current = int;
        for _ in 0..depth {
            current = builder.type_positional(&[current, current], Span::EMPTY);
        }
        (builder.finish().with_layout_context(pool), current)
    }

    fn shared_nested_type(pool: &mut InternPool) -> (Uir, TypeExprId) {
        shared_nested_type_at_depth(pool, 30)
    }

    fn expanded_nested_type(pool: &mut InternPool, depth: usize) -> (Uir, TypeExprId) {
        let mut builder = UirBuilder::new();
        let int = pool.intern_str("int");
        let mut level = (0..1usize << depth)
            .map(|index| {
                let span = Span::in_source(crate::source::SourceId::NONE, index, index + 1);
                builder.type_name(int, false, span)
            })
            .collect::<Vec<_>>();
        for _ in 0..depth {
            level = level
                .chunks(2)
                .map(|pair| builder.type_positional(&[pair[0], pair[1]], Span::EMPTY))
                .collect();
        }
        (builder.finish().with_layout_context(pool), level[0])
    }

    #[test]
    fn shared_type_exprs_are_hashed_once_and_match_copies() {
        let mut first_pool = InternPool::new();
        let (first_uir, first_root) = shared_nested_type(&mut first_pool);
        let mut first_cache = TypeExprFingerprintCache::new(&first_uir);

        let first = first_cache
            .fingerprint(
                &first_uir,
                &first_pool,
                first_root,
                DeclarationKind::Struct,
                0,
            )
            .unwrap();

        assert_eq!(first_cache.values.iter().flatten().count(), 31);
        assert_eq!(
            first_cache
                .fingerprint(
                    &first_uir,
                    &first_pool,
                    first_root,
                    DeclarationKind::Struct,
                    0
                )
                .unwrap(),
            first
        );
        let mut second_pool = InternPool::new();
        second_pool.intern_str("padding");
        let (second_uir, second_root) = shared_nested_type(&mut second_pool);
        let mut second_cache = TypeExprFingerprintCache::new(&second_uir);
        assert_eq!(
            second_cache
                .fingerprint(
                    &second_uir,
                    &second_pool,
                    second_root,
                    DeclarationKind::Struct,
                    0
                )
                .unwrap(),
            first
        );
    }

    #[test]
    fn shared_and_expanded_type_graphs_have_the_same_fingerprint() {
        let mut pool = InternPool::new();
        let (shared_uir, shared_root) = shared_nested_type_at_depth(&mut pool, 4);
        let (expanded_uir, expanded_root) = expanded_nested_type(&mut pool, 4);
        let mut shared_cache = TypeExprFingerprintCache::new(&shared_uir);
        let mut expanded_cache = TypeExprFingerprintCache::new(&expanded_uir);

        let shared = shared_cache
            .fingerprint(&shared_uir, &pool, shared_root, DeclarationKind::Struct, 0)
            .unwrap();
        let expanded = expanded_cache
            .fingerprint(
                &expanded_uir,
                &pool,
                expanded_root,
                DeclarationKind::Struct,
                0,
            )
            .unwrap();

        assert_ne!(shared_root, expanded_root);
        assert_eq!(shared, expanded);
        assert_eq!(shared_cache.values.iter().flatten().count(), 5);
        assert_eq!(expanded_cache.values.iter().flatten().count(), 31);
    }

    #[test]
    fn direct_registration_rejects_out_of_range_type_expr_and_rolls_back() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
        let mut pool = InternPool::new();
        let mut uir = nominal_uir(&mut pool, source, true);
        let original = uir.struct_decls[0].fields[0].type_expr;
        uir.struct_decls[0].fields[0].type_expr = TypeExprId::from_raw(999);

        let result = register_declarations(&mut context, &uir, &pool);

        assert!(matches!(result, Err(DeclarationError::InvalidUir(_))));
        assert!(context.declarations().is_empty());
        uir.struct_decls[0].fields[0].type_expr = original;
        let ids = register_declarations(&mut context, &uir, &pool).unwrap();
        assert_eq!(ids.functions[0].index(), 0);
        assert_eq!(ids.structs[0].index(), 1);
    }

    #[test]
    fn direct_registration_rejects_type_expr_cycles() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
        let mut pool = InternPool::new();
        let mut builder = UirBuilder::new();
        let int = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
        let cycle = builder.type_positional(&[int], Span::EMPTY);
        builder.add_function(pool.intern_str("main"), vec![], None, &[], Span::EMPTY);
        builder.add_struct_decl(UirStructDecl {
            name: pool.intern_str("Point"),
            name_span: Span::EMPTY,
            attrs: crate::ast::StructAttrs::default(),
            fields: vec![UirStructField {
                name: pool.intern_str("value"),
                type_expr: cycle,
                span: Span::EMPTY,
            }],
            span: Span::EMPTY,
            source_index: 0,
        });
        let mut uir = builder.finish().with_layout_context(&pool);
        uir.type_expr_lists[0] = cycle;
        uir.func_bodies[0].span.source = source;
        uir.struct_decls[0].span.source = source;

        let result = register_declarations(&mut context, &uir, &pool);

        assert!(matches!(result, Err(DeclarationError::InvalidUir(_))));
        assert!(context.declarations().is_empty());
    }

    #[test]
    fn nominal_ids_keep_per_kind_uir_indices() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "nominal".into());
        let mut pool = InternPool::new();
        let mut uir = nominal_uir(&mut pool, source, false);
        uir.struct_decls[0].source_index = 1;
        let mut second = uir.struct_decls[0].clone();
        second.name = pool.intern_str("Second");
        second.span = Span::in_source(source, 20, 24);
        second.source_index = 0;
        uir.struct_decls.push(second);

        let ids = register_declarations(&mut context, &uir, &pool).unwrap();

        assert_eq!(
            context.declarations().name(ids.structs[0]).unwrap(),
            "Point"
        );
        assert_eq!(
            context.declarations().name(ids.structs[1]).unwrap(),
            "Second"
        );
        assert!(ids.structs[1].index() < ids.structs[0].index());
    }

    #[test]
    fn family_short_name_suffix_collision_is_rejected() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "family".into());
        let mut pool = InternPool::new();
        let uir = nominal_uir(&mut pool, source, false);
        register_declarations(&mut context, &uir, &pool).unwrap();
        let mut mutated = uir.clone();
        mutated.error_families[0].member_names[0] = pool.intern_str("ailed");

        let result = register_declarations(&mut context, &mutated, &pool);

        assert!(matches!(
            result,
            Err(DeclarationError::InvalidFamilyLink { .. })
        ));
    }

    #[test]
    fn family_validation_covers_unlinked_member_names() {
        let mut context = CompilationContext::new();
        let source = context.register_source(PathBuf::from("main.ryo"), "family".into());
        let mut pool = InternPool::new();
        let mut uir = nominal_uir(&mut pool, source, false);
        uir.error_families[0]
            .member_names
            .push(StringId::from_raw(999));
        uir.error_families[0].members.push(StringId::from_raw(999));

        let result = register_declarations(&mut context, &uir, &pool);

        assert!(matches!(result, Err(DeclarationError::InvalidName { .. })));
        assert!(context.declarations().is_empty());
    }

    #[test]
    fn invalid_family_links_are_rejected_before_registration() {
        for case in 0..9 {
            let mut context = CompilationContext::new();
            let source = context.register_source(PathBuf::from("main.ryo"), "family".into());
            let mut pool = InternPool::new();
            let mut uir = nominal_uir(&mut pool, source, false);
            match case {
                0 => uir.error_decls[0].family.as_mut().unwrap().family = 99,
                1 => uir.error_decls[0].family.as_mut().unwrap().member = 99,
                2 => uir.error_decls[0].name = pool.intern_str("Other.Failed"),
                3 => uir.error_families[0].member_names[0] = pool.intern_str("Other"),
                4 => {
                    let qualified = pool.intern_str("Family.Other.Failed");
                    uir.error_decls[0].name = qualified;
                    uir.error_families[0].members[0] = qualified;
                }
                5 => uir.error_families[0]
                    .member_names
                    .push(pool.intern_str("Unpaired")),
                6 => {
                    let duplicate = uir.error_decls[0].clone();
                    uir.error_decls.push(duplicate);
                }
                7 | 8 => {
                    uir.error_families[0]
                        .member_names
                        .push(pool.intern_str("Spare"));
                    let qualified = if case == 7 {
                        "Family.Spare"
                    } else {
                        "Family.Other.Spare"
                    };
                    uir.error_families[0]
                        .members
                        .push(pool.intern_str(qualified));
                }
                _ => unreachable!(),
            }

            let result = register_declarations(&mut context, &uir, &pool);
            let expected_index = usize::from(case == 6);
            let expected_kind = if matches!(case, 0 | 1 | 2 | 6) {
                DeclarationKind::Error
            } else {
                DeclarationKind::ErrorFamily
            };

            assert!(
                matches!(
                    &result,
                    Err(DeclarationError::InvalidFamilyLink { kind, uir_index })
                        if *uir_index == expected_index && *kind == expected_kind
                ),
                "case {case}: {result:?}"
            );
            assert!(context.declarations().is_empty(), "case {case}");
            let table = context.declarations();
            assert_eq!(table.declarations.capacity(), 0, "case {case}");
            assert_eq!(table.names.capacity(), 0, "case {case}");
            assert_eq!(table.name_bytes.capacity(), 0, "case {case}");
            assert_eq!(table.by_registration_key.capacity(), 0, "case {case}");
        }
    }
}
