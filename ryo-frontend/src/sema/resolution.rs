use super::Sema;
use ryo_core::declaration::DeclId;
use ryo_core::diag::{Diag, DiagCode};
use ryo_core::types::{EnumVariantDef, StringId, StructFlags, TypeId, TypeKind};
use ryo_core::uir::{Span, TypeExprId, UirTypeExprKind};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
thread_local! {
    static DEFINE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MAX_DEFINE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static STRUCT_DEFINE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) struct DefineDepth;

#[cfg(test)]
impl DefineDepth {
    fn enter() -> Self {
        DEFINE_DEPTH.with(|depth| {
            let next = depth.get() + 1;
            depth.set(next);
            MAX_DEFINE_DEPTH.with(|max| max.set(max.get().max(next)));
        });
        Self
    }

    pub(super) fn reset_max() {
        MAX_DEFINE_DEPTH.with(|max| max.set(0));
    }

    pub(super) fn max() -> usize {
        MAX_DEFINE_DEPTH.with(|max| max.get())
    }

    fn note_struct_define() {
        STRUCT_DEFINE_CALLS.with(|calls| calls.set(calls.get() + 1));
    }

    pub(super) fn reset_struct_define_calls() {
        STRUCT_DEFINE_CALLS.with(|calls| calls.set(0));
    }

    pub(super) fn struct_define_calls() -> usize {
        STRUCT_DEFINE_CALLS.with(|calls| calls.get())
    }
}

#[cfg(test)]
impl Drop for DefineDepth {
    fn drop(&mut self) {
        DEFINE_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefState {
    Pending,
    InProgress,
    Defined,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NominalEntry {
    Struct(DeclId, usize),
    Enum(DeclId, usize),
    Error(DeclId, usize),
    Family(DeclId, usize),
}

impl NominalEntry {
    fn id(&self) -> DeclId {
        match *self {
            Self::Struct(id, _) | Self::Enum(id, _) | Self::Error(id, _) | Self::Family(id, _) => {
                id
            }
        }
    }

    fn name(self, uir: &ryo_core::uir::Uir) -> StringId {
        match self {
            Self::Struct(_, index) => uir.struct_decls[index].name,
            Self::Enum(_, index) => uir.enum_decls[index].name,
            Self::Error(_, index) => uir.error_decls[index].name,
            Self::Family(_, index) => uir.error_families[index].name,
        }
    }
}

type ResolvedFields = (Vec<(StringId, TypeId, Span)>, bool);

struct FieldProgress {
    next_field: usize,
    resolved: Vec<(StringId, TypeId, Span)>,
    failed: bool,
}

struct NominalResolver<'a, 'b> {
    sema: &'a mut Sema<'b>,
    uir: &'b ryo_core::uir::Uir,
    entries: HashMap<StringId, NominalEntry>,
    by_id: Vec<Option<NominalEntry>>,
    states: Vec<Option<DefState>>,
    declaration_base: usize,
    sparse_slots: Option<HashMap<DeclId, usize>>,
    occupied_names: HashSet<StringId>,
    family_names: HashSet<StringId>,
    family_accepted: Vec<bool>,
    family_seen: Vec<HashSet<StringId>>,
    accepted_family_members: Vec<Vec<DeclId>>,
    validated_enum_variants: HashSet<(DeclId, usize)>,
    field_progress: HashMap<(DeclId, usize), FieldProgress>,
    cycle_diagnostics: HashSet<(DeclId, usize, StringId, DeclId)>,
}

pub(super) fn check_nominal_sources(
    uir: &ryo_core::uir::Uir,
    context: &ryo_core::compilation::DeclarationContext,
    sink: &mut ryo_core::diag::DiagSink,
) -> Option<ryo_core::declaration::DeclarationError> {
    let mut stale = None;
    for body in &uir.func_bodies {
        let span = body.span;
        if span.source != ryo_core::source::SourceId::NONE
            && let Err(error) = context.sources().require_current(span.source)
        {
            stale.get_or_insert(ryo_core::declaration::DeclarationError::InvalidSource(
                error,
            ));
            sink.emit(Diag::error(
                span,
                DiagCode::InternalError,
                format!("stale function declaration source: {error}"),
            ));
        }
    }
    if stale.is_some() {
        return stale;
    }
    if uir.struct_decls.is_empty()
        && uir.enum_decls.is_empty()
        && uir.error_decls.is_empty()
        && uir.error_families.is_empty()
    {
        return None;
    }
    let spans = uir
        .struct_decls
        .iter()
        .map(|decl| decl.span)
        .chain(uir.enum_decls.iter().map(|decl| decl.span))
        .chain(uir.error_decls.iter().map(|decl| decl.span))
        .chain(uir.error_families.iter().map(|decl| decl.span));
    for span in spans {
        if span.source != ryo_core::source::SourceId::NONE
            && let Err(error) = context.sources().require_current(span.source)
        {
            stale.get_or_insert(ryo_core::declaration::DeclarationError::InvalidSource(
                error,
            ));
            sink.emit(Diag::error(
                span,
                DiagCode::InternalError,
                format!("stale nominal declaration source: {error}"),
            ));
        }
    }
    stale
}

pub(super) fn declare_and_define(sema: &mut super::preparation::SemaPreparation<'_>) -> bool {
    if sema.units.is_none() {
        return false;
    }
    let uir = sema.uir;
    if uir.struct_decls.is_empty()
        && uir.enum_decls.is_empty()
        && uir.error_decls.is_empty()
        && uir.error_families.is_empty()
    {
        return true;
    }
    let mut resolver = NominalResolver::new(sema);
    resolver.declare_all();
    resolver.define_all();
    true
}

pub(super) fn utf8_error(sema: &mut Sema<'_>) -> TypeId {
    let name = sema.type_names.utf8_error;
    if let Some(&ty) = sema.error_types.get(&name) {
        return ty;
    }
    let decl = match sema.context.register_utf8_error() {
        Ok(decl) => decl,
        Err(error) => {
            sema.sink.emit(Diag::error(
                Span::EMPTY,
                DiagCode::InternalError,
                format!("declaration registration failed: {error}"),
            ));
            let ty = sema.pool.error_type();
            sema.error_types.insert(name, ty);
            return ty;
        }
    };
    let declared = sema.pool.declare_error(decl, name);
    let field = sema.pool.intern_str("0");
    let str_ty = sema.pool.str_();
    let ty = sema.pool.define_error(
        declared,
        EnumVariantDef {
            name,
            kind: ryo_core::types::VariantKind::Tuple,
            fields: vec![(field, str_ty)],
        },
    );
    sema.error_types.insert(name, ty);
    sema.defined_layouts.insert(ty);
    ty
}

pub(super) fn error_type(sema: &mut Sema<'_>, name: StringId) -> Option<TypeId> {
    if name == sema.type_names.utf8_error {
        Some(utf8_error(sema))
    } else {
        sema.error_types.get(&name).copied()
    }
}

impl<'a, 'b> NominalResolver<'a, 'b> {
    fn new(sema: &'a mut super::preparation::SemaPreparation<'b>) -> Self {
        let uir = sema.uir;
        let sema: &'a mut Sema<'b> = sema;
        let utf8_name = sema.type_names.utf8_error;
        let family_count = uir.error_families.len();
        let declaration_count = sema.declaration_ids.structs.len()
            + sema.declaration_ids.enums.len()
            + sema.declaration_ids.errors.len()
            + sema.declaration_ids.error_families.len();
        let declaration_ids = sema
            .declaration_ids
            .structs
            .iter()
            .chain(&sema.declaration_ids.enums)
            .chain(&sema.declaration_ids.errors)
            .chain(&sema.declaration_ids.error_families);
        let declaration_indices = declaration_ids.clone().map(|decl| decl.index());
        let declaration_base = declaration_indices.clone().min().unwrap_or(0);
        let contiguous = declaration_indices
            .max()
            .is_none_or(|max| max - declaration_base + 1 == declaration_count);
        let sparse_slots = if contiguous {
            None
        } else {
            let mut slots = HashMap::with_capacity(declaration_count);
            for (slot, &decl) in declaration_ids.enumerate() {
                let previous = slots.insert(decl, slot);
                debug_assert!(previous.is_none(), "duplicate nominal declaration ID");
            }
            Some(slots)
        };
        Self {
            sema,
            uir,
            entries: HashMap::new(),
            by_id: vec![None; declaration_count],
            states: vec![None; declaration_count],
            declaration_base,
            sparse_slots,
            occupied_names: HashSet::from([utf8_name]),
            family_names: HashSet::new(),
            family_accepted: vec![false; family_count],
            family_seen: vec![HashSet::new(); family_count],
            accepted_family_members: vec![Vec::new(); family_count],
            validated_enum_variants: HashSet::new(),
            field_progress: HashMap::new(),
            cycle_diagnostics: HashSet::new(),
        }
    }

    fn slot(&self, decl_id: DeclId) -> usize {
        if let Some(slots) = &self.sparse_slots {
            return slots[&decl_id];
        }
        decl_id
            .index()
            .checked_sub(self.declaration_base)
            .expect("declaration is outside the current resolver")
    }

    fn insert_entry(&mut self, name: StringId, entry: NominalEntry) {
        let slot = self.slot(entry.id());
        self.by_id[slot] = Some(entry);
        self.entries.insert(name, entry);
    }

    fn entry(&self, decl_id: DeclId) -> NominalEntry {
        self.by_id[self.slot(decl_id)].expect("nominal declaration must be registered")
    }

    fn state(&self, decl_id: DeclId) -> Option<DefState> {
        self.states[self.slot(decl_id)]
    }

    fn set_state(&mut self, decl_id: DeclId, state: DefState) {
        let slot = self.slot(decl_id);
        if state == DefState::Failed
            && let Some(NominalEntry::Family(_, index)) = self.by_id[slot]
        {
            let name = self.uir.error_families[index].name;
            self.sema.failed_error_families.insert(name);
        }
        self.states[slot] = Some(state);
    }

    fn declare_all(&mut self) {
        let mut declarations = Vec::new();
        let mut family_error_decls = vec![Vec::new(); self.uir.error_families.len()];
        for (index, decl) in self.uir.struct_decls.iter().enumerate() {
            declarations.push((
                decl.source_index,
                NominalEntry::Struct(self.sema.declaration_ids.structs[index], index),
            ));
        }
        for (index, decl) in self.uir.enum_decls.iter().enumerate() {
            declarations.push((
                decl.source_index,
                NominalEntry::Enum(self.sema.declaration_ids.enums[index], index),
            ));
        }
        for (index, decl) in self.uir.error_families.iter().enumerate() {
            declarations.push((
                decl.source_index,
                NominalEntry::Family(self.sema.declaration_ids.error_families[index], index),
            ));
        }
        for (index, decl) in self.uir.error_decls.iter().enumerate() {
            let Some(link) = decl.family else {
                declarations.push((
                    decl.source_index,
                    NominalEntry::Error(self.sema.declaration_ids.errors[index], index),
                ));
                continue;
            };
            let Ok(family_index) = usize::try_from(link.family) else {
                continue;
            };
            if let Some(members) = family_error_decls.get_mut(family_index) {
                members.push(index);
            }
        }
        declarations.sort_by_key(|&(source_index, _)| source_index);
        for (_, entry) in declarations {
            match entry {
                NominalEntry::Struct(_, index) => self.declare_struct(index),
                NominalEntry::Enum(_, index) => self.declare_enum(index),
                NominalEntry::Error(_, index) => self.declare_error(index),
                NominalEntry::Family(_, index) => {
                    self.declare_family(index);
                    for &error_index in &family_error_decls[index] {
                        let link = self.uir.error_decls[error_index]
                            .family
                            .expect("indexed family member must retain its link");
                        self.declare_family_member(error_index, link);
                    }
                }
            }
        }
        for index in 0..self.uir.error_families.len() {
            if !self.family_accepted[index] {
                continue;
            }
            let name = self.uir.error_families[index].name;
            let members = self.accepted_family_members[index].clone();
            self.sema.error_family_member_decls.insert(name, members);
        }
    }

    fn declare_struct(&mut self, index: usize) {
        let decl = self.uir.struct_decls[index].clone();
        let name = decl.name;
        if self.reject_utf8_name(name, decl.name_span) {
            return;
        }
        if matches!(self.entries.get(&name), Some(NominalEntry::Struct(..))) {
            self.sema.sink.emit(Diag::error(
                decl.name_span,
                DiagCode::DuplicateDeclaration,
                format!(
                    "duplicate struct declaration: '{}'",
                    self.sema.pool.str(name)
                ),
            ));
            return;
        }
        if self.reject_cross_kind(name, decl.name_span) {
            return;
        }
        let decl_id = self.sema.declaration_ids.structs[index];
        let ty = self.sema.pool.declare_struct(decl_id, name);
        self.sema.struct_types.insert(name, ty);
        self.insert_entry(name, NominalEntry::Struct(decl_id, index));
        self.set_state(decl_id, DefState::Pending);
        self.occupied_names.insert(name);
    }

    fn declare_enum(&mut self, index: usize) {
        let decl = self.uir.enum_decls[index].clone();
        let name = decl.name;
        if self.reject_utf8_name(name, decl.name_span) {
            return;
        }
        if matches!(self.entries.get(&name), Some(NominalEntry::Enum(..))) {
            self.sema.sink.emit(Diag::error(
                decl.name_span,
                DiagCode::DuplicateDeclaration,
                format!("duplicate enum declaration: '{}'", self.sema.pool.str(name)),
            ));
            return;
        }
        if self.reject_cross_kind(name, decl.name_span) {
            return;
        }
        let decl_id = self.sema.declaration_ids.enums[index];
        let ty = self.sema.pool.declare_enum(decl_id, name);
        self.sema.enum_types.insert(name, ty);
        self.insert_entry(name, NominalEntry::Enum(decl_id, index));
        self.set_state(decl_id, DefState::Pending);
        self.occupied_names.insert(name);
    }

    fn declare_family(&mut self, index: usize) {
        let decl = &self.uir.error_families[index];
        let name = decl.name;
        let name_span = decl.name_span;
        let has_members = !decl.members.is_empty();
        if self.reject_utf8_name(name, name_span) {
            return;
        }
        if !has_members {
            return;
        }
        if self.family_names.contains(&name) {
            self.sema.sink.emit(Diag::error(
                name_span,
                DiagCode::DuplicateDeclaration,
                format!(
                    "error family '{}' cannot be extended or redeclared",
                    self.sema.pool.str(name)
                ),
            ));
            return;
        }
        if self.reject_cross_kind(name, name_span) {
            return;
        }

        let decl_id = self.sema.declaration_ids.error_families[index];
        self.family_accepted[index] = true;
        self.family_names.insert(name);
        self.occupied_names.insert(name);
        self.insert_entry(name, NominalEntry::Family(decl_id, index));
        self.set_state(decl_id, DefState::Pending);
        self.sema.error_families.insert(name, Vec::new());
        let member_names = self.uir.error_families[index].member_names.clone();
        self.sema
            .error_family_members
            .insert(name, member_names.clone());
        for member in member_names {
            let owners = self.sema.error_family_owners.entry(member).or_default();
            if !owners.contains(&name) {
                owners.push(name);
                let pool = &self.sema.pool;
                owners.sort_by(|a, b| pool.str(*a).cmp(pool.str(*b)));
            }
        }
    }

    fn declare_error(&mut self, index: usize) {
        if let Some(link) = self.uir.error_decls[index].family {
            self.declare_family_member(index, link);
            return;
        }
        let decl = &self.uir.error_decls[index];
        let name = decl.name;
        let name_span = decl.payload.span;
        if self.reject_utf8_name(name, name_span) {
            return;
        }
        if matches!(self.entries.get(&name), Some(NominalEntry::Error(..))) {
            self.sema.sink.emit(Diag::error(
                name_span,
                DiagCode::DuplicateDeclaration,
                format!(
                    "duplicate error declaration: '{}'",
                    self.sema.pool.str(name)
                ),
            ));
            return;
        }
        if self.reject_cross_kind(name, name_span) {
            return;
        }
        self.insert_error(index, name);
    }

    fn declare_family_member(&mut self, index: usize, link: ryo_core::uir::UirErrorMemberLink) {
        let family_index = usize::try_from(link.family).expect("family index fits usize");
        let member_index = usize::try_from(link.member).expect("member index fits usize");
        let Some(family) = self.uir.error_families.get(family_index) else {
            return;
        };
        let Some((&short_name, &qualified)) = family
            .member_names
            .get(member_index)
            .zip(family.members.get(member_index))
        else {
            return;
        };
        let name = self.uir.error_decls[index].name;
        if qualified != name {
            return;
        }
        let root = family.name;
        if !self.family_accepted[family_index] {
            return;
        }
        let name_span = self.uir.error_decls[index].payload.span;
        if !self.family_seen[family_index].insert(short_name) {
            self.sema.sink.emit(Diag::error(
                name_span,
                DiagCode::DuplicateVariant,
                format!(
                    "duplicate member '{}' in error family '{}'",
                    self.sema.pool.str(short_name),
                    self.sema.pool.str(root)
                ),
            ));
            return;
        }
        if self.reject_utf8_name(name, name_span) || self.reject_cross_kind(name, name_span) {
            return;
        }
        let decl_id = self.sema.declaration_ids.errors[index];
        self.insert_error(index, name);
        self.accepted_family_members[family_index].push(decl_id);
    }

    fn insert_error(&mut self, index: usize, name: StringId) -> TypeId {
        let decl_id = self.sema.declaration_ids.errors[index];
        let ty = self.sema.pool.declare_error(decl_id, name);
        self.sema.error_types.insert(name, ty);
        self.insert_entry(name, NominalEntry::Error(decl_id, index));
        self.set_state(decl_id, DefState::Pending);
        self.occupied_names.insert(name);
        ty
    }

    fn reject_utf8_name(&mut self, name: StringId, span: Span) -> bool {
        if name != self.sema.type_names.utf8_error {
            return false;
        }
        self.sema.sink.emit(Diag::error(
            span,
            DiagCode::DuplicateDeclaration,
            "duplicate declaration of compiler-known type 'Utf8Error'",
        ));
        true
    }

    fn reject_cross_kind(&mut self, name: StringId, span: Span) -> bool {
        if !self.occupied_names.contains(&name) {
            return false;
        }
        self.sema.sink.emit(Diag::error(
            span,
            DiagCode::DuplicateDeclaration,
            format!(
                "type '{}' is declared with more than one kind",
                self.sema.pool.str(name)
            ),
        ));
        true
    }

    fn define_all(&mut self) {
        let mut order = Vec::new();
        for (index, decl) in self.uir.struct_decls.iter().enumerate() {
            let decl_id = self.sema.declaration_ids.structs[index];
            if self.entries.get(&decl.name).map(NominalEntry::id) == Some(decl_id) {
                order.push(decl_id);
            }
        }
        for (index, decl) in self.uir.enum_decls.iter().enumerate() {
            let decl_id = self.sema.declaration_ids.enums[index];
            if self.entries.get(&decl.name).map(NominalEntry::id) == Some(decl_id) {
                order.push(decl_id);
            }
        }
        for (index, decl) in self.uir.error_families.iter().enumerate() {
            let decl_id = self.sema.declaration_ids.error_families[index];
            if self.entries.get(&decl.name).map(NominalEntry::id) == Some(decl_id) {
                order.push(decl_id);
            }
        }
        for (index, decl) in self.uir.error_decls.iter().enumerate() {
            let decl_id = self.sema.declaration_ids.errors[index];
            if self.entries.get(&decl.name).map(NominalEntry::id) == Some(decl_id) {
                order.push(decl_id);
            }
        }
        for decl_id in self.dependency_order(&order) {
            self.define(decl_id);
        }

        let error = self.sema.pool.error_type();
        for (index, state) in self.states.iter().copied().enumerate() {
            if state != Some(DefState::Failed) {
                continue;
            }
            match self.by_id[index].expect("nominal declaration must be registered") {
                NominalEntry::Struct(_, index) => {
                    let name = self.uir.struct_decls[index].name;
                    self.sema.struct_types.insert(name, error);
                }
                NominalEntry::Enum(_, index) => {
                    let name = self.uir.enum_decls[index].name;
                    self.sema.enum_types.insert(name, error);
                }
                NominalEntry::Error(_, index) => {
                    let name = self.uir.error_decls[index].name;
                    self.sema.error_types.insert(name, error);
                }
                NominalEntry::Family(..) => {}
            }
        }
        if let Some(cache) = &mut self.sema.type_expr_cache {
            cache.fill([None, None]);
        }
    }

    fn dependency_order(&self, source_order: &[DeclId]) -> Vec<DeclId> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum VisitState {
            InProgress,
            Done,
        }

        if source_order
            .iter()
            .any(|&name| self.has_duplicate_nominal_fields(name))
        {
            return source_order.to_vec();
        }

        let mut states = HashMap::new();
        let mut ordered = Vec::with_capacity(source_order.len());
        let mut has_cycle = false;
        for &root in source_order {
            if states.get(&root) == Some(&VisitState::Done) {
                continue;
            }
            let mut work = vec![(root, false)];
            while let Some((name, finish)) = work.pop() {
                if finish {
                    if states.get(&name) == Some(&VisitState::InProgress) {
                        states.insert(name, VisitState::Done);
                        ordered.push(name);
                    }
                    continue;
                }
                match states.get(&name) {
                    Some(VisitState::InProgress) => {
                        has_cycle = true;
                        continue;
                    }
                    Some(VisitState::Done) => continue,
                    None => {}
                }
                states.insert(name, VisitState::InProgress);
                work.push((name, true));
                for dependency in self.nominal_dependencies(name).into_iter().rev() {
                    if states.get(&dependency) != Some(&VisitState::Done) {
                        work.push((dependency, false));
                    }
                }
            }
        }
        if has_cycle {
            source_order.to_vec()
        } else {
            ordered
        }
    }

    fn has_duplicate_nominal_fields(&self, decl_id: DeclId) -> bool {
        match self.entry(decl_id) {
            NominalEntry::Struct(_, index) => {
                let fields = &self.uir.struct_decls[index].fields;
                let mut seen = HashSet::with_capacity(fields.len());
                fields.iter().any(|field| !seen.insert(field.name))
            }
            NominalEntry::Enum(_, index) => {
                self.uir.enum_decls[index].variants.iter().any(|variant| {
                    let mut seen = HashSet::with_capacity(variant.fields.len());
                    variant.fields.iter().any(|field| !seen.insert(field.name))
                })
            }
            NominalEntry::Error(_, index) => {
                let fields = &self.uir.error_decls[index].payload.fields;
                let mut seen = HashSet::with_capacity(fields.len());
                fields.iter().any(|field| !seen.insert(field.name))
            }
            NominalEntry::Family(..) => false,
        }
    }

    fn nominal_dependencies(&self, decl_id: DeclId) -> Vec<DeclId> {
        let entry = self.entry(decl_id);
        if let NominalEntry::Family(_, index) = entry {
            return self.accepted_family_members[index].clone();
        }
        let mut refs = Vec::new();
        match entry {
            NominalEntry::Struct(_, index) => {
                for field in &self.uir.struct_decls[index].fields {
                    named_refs_in(self.sema, field.type_expr, &mut refs);
                }
            }
            NominalEntry::Enum(_, index) => {
                for variant in &self.uir.enum_decls[index].variants {
                    for field in &variant.fields {
                        named_refs_in(self.sema, field.type_expr, &mut refs);
                    }
                }
            }
            NominalEntry::Error(_, index) => {
                for field in &self.uir.error_decls[index].payload.fields {
                    named_refs_in(self.sema, field.type_expr, &mut refs);
                }
            }
            NominalEntry::Family(..) => unreachable!(),
        }
        refs.into_iter()
            .filter(|&(name, is_view, _)| {
                !is_view && !self.sema.is_primitive(name) && self.entries.contains_key(&name)
            })
            .map(|(name, _, _)| self.entries[&name].id())
            .collect()
    }

    fn define(&mut self, decl_id: DeclId) {
        if self.state(decl_id) != Some(DefState::Pending) {
            return;
        }
        #[cfg(test)]
        let _depth = DefineDepth::enter();
        let mut work = vec![decl_id];
        while let Some(current) = work.last().copied() {
            match self
                .state(current)
                .expect("nominal state must be registered")
            {
                DefState::Pending => {
                    self.set_state(current, DefState::InProgress);
                }
                DefState::InProgress => {}
                DefState::Defined | DefState::Failed => {
                    work.pop();
                    continue;
                }
            }
            let completed = match self.entry(current) {
                NominalEntry::Struct(_, index) => self.define_struct(index, &mut work),
                NominalEntry::Enum(_, index) => self.define_enum(index, &mut work),
                NominalEntry::Error(_, index) => self.define_error(index, &mut work),
                NominalEntry::Family(_, index) => self.define_error_family(index, &mut work),
            };
            if completed.is_some() {
                work.pop();
            }
        }
    }

    fn order_ref(
        &mut self,
        owner: (DeclId, usize),
        name: StringId,
        span: Span,
        field: StringId,
        work: &mut Vec<DeclId>,
    ) -> Option<bool> {
        if name == self.sema.type_names.utf8_error {
            return Some(false);
        }
        let noun = if self.sema.struct_types.contains_key(&name) {
            "struct"
        } else if self.sema.enum_types.contains_key(&name) {
            "enum"
        } else if self.sema.error_types.contains_key(&name) {
            "error"
        } else if self.sema.error_families.contains_key(&name) {
            "error set"
        } else {
            return Some(false);
        };
        let Some(entry) = self.entries.get(&name).copied() else {
            return Some(false);
        };
        let dependency = entry.id();
        match self
            .state(dependency)
            .expect("nominal state must be registered")
        {
            DefState::InProgress => {
                if self
                    .cycle_diagnostics
                    .insert((owner.0, owner.1, field, dependency))
                {
                    self.sema.sink.emit(Diag::error(
                        span,
                        DiagCode::InfiniteSize,
                        format!(
                            "{noun} '{}' cannot contain itself by value: field '{}' has type '{}', which would make its size infinite",
                            self.sema.pool.str(name),
                            self.sema.pool.str(field),
                            self.sema.pool.str(name),
                        ),
                    ));
                }
                Some(true)
            }
            DefState::Pending => {
                work.push(dependency);
                None
            }
            DefState::Defined => Some(false),
            DefState::Failed => Some(true),
        }
    }

    fn resolve_fields(
        &mut self,
        owner: (DeclId, usize),
        fields: &[(StringId, TypeExprId, Span)],
        work: &mut Vec<DeclId>,
    ) -> Option<ResolvedFields> {
        let mut progress = self
            .field_progress
            .remove(&owner)
            .unwrap_or_else(|| FieldProgress {
                next_field: 0,
                resolved: Vec::with_capacity(fields.len()),
                failed: false,
            });
        let mut refs = Vec::new();
        for (field_index, &(field_name, type_expr, span)) in
            fields.iter().enumerate().skip(progress.next_field)
        {
            refs.clear();
            named_refs_in(self.sema, type_expr, &mut refs);
            for &(name, is_view, ref_span) in &refs {
                if is_view || self.sema.is_primitive(name) {
                    continue;
                }
                let Some(failed_dependency) =
                    self.order_ref(owner, name, ref_span, field_name, work)
                else {
                    self.field_progress.insert(owner, progress);
                    return None;
                };
                progress.failed |= failed_dependency;
            }
            let ty = self.sema.resolve_type_expr(type_expr, false);
            progress.failed |= self.sema.pool.is_error(ty);
            progress.resolved.push((field_name, ty, span));
            progress.next_field = field_index + 1;
        }
        Some((progress.resolved, progress.failed))
    }

    fn check_derive_eq(
        &mut self,
        name: StringId,
        fields: impl Iterator<Item = (StringId, TypeId, Span)>,
    ) {
        for (field, ty, span) in fields {
            if self.sema.pool.is_eq_capable(ty) {
                continue;
            }
            self.sema.sink.emit(Diag::error(
                span,
                DiagCode::DeriveFieldNotEq,
                format!(
                    "cannot derive 'Eq' for '{}': field '{}' of type '{}' is not Eq-capable",
                    self.sema.pool.str(name),
                    self.sema.pool.str(field),
                    self.sema.pool.display(ty),
                ),
            ));
        }
    }

    fn reject_duplicate_fields(
        &mut self,
        name: StringId,
        kind: &str,
        fields: &[(StringId, TypeExprId, Span)],
        emit_diags: bool,
    ) -> bool {
        let mut seen = Vec::with_capacity(fields.len());
        let mut failed = false;
        for &(field, _, span) in fields {
            if seen.contains(&field) {
                if emit_diags {
                    self.sema.sink.emit(Diag::error(
                        span,
                        DiagCode::DuplicateStructField,
                        format!(
                            "field '{}' is specified more than once in {kind} '{}'",
                            self.sema.pool.str(field),
                            self.sema.pool.str(name),
                        ),
                    ));
                }
                failed = true;
            } else {
                seen.push(field);
            }
        }
        failed
    }

    fn define_struct(&mut self, index: usize, work: &mut Vec<DeclId>) -> Option<()> {
        #[cfg(test)]
        DefineDepth::note_struct_define();
        let decl = self.uir.struct_decls[index].clone();
        let name = decl.name;
        let decl_id = self.sema.declaration_ids.structs[index];
        let source_fields = decl
            .fields
            .iter()
            .map(|field| (field.name, field.type_expr, field.span))
            .collect::<Vec<_>>();
        if self.reject_duplicate_fields(name, "struct", &source_fields, true) {
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        let (fields, failed) = self.resolve_fields((decl_id, 0), &source_fields, work)?;
        if failed {
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        if decl.attrs.derive_eq {
            self.check_derive_eq(name, fields.iter().copied());
        }
        let field_types = fields
            .iter()
            .map(|&(field, ty, _)| (field, ty))
            .collect::<Vec<_>>();
        let declared = self.sema.struct_types[&name];
        let ty = self.sema.pool.define_struct(
            declared,
            name,
            &field_types,
            StructFlags {
                derive_eq: decl.attrs.derive_eq,
                repr_c: decl.attrs.repr_c,
            },
        );
        self.sema.struct_types.insert(name, ty);
        self.sema.defined_layouts.insert(ty);
        self.set_state(decl_id, DefState::Defined);
        for (_, ty, span) in fields {
            if self.sema.pool.is_view(ty) {
                self.sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ViewFieldType,
                    format!(
                        "struct fields must be owned values; '{}' is a projection (Rule 6)",
                        self.sema.pool.display(ty)
                    ),
                ));
            }
        }
        Some(())
    }

    fn define_enum(&mut self, index: usize, work: &mut Vec<DeclId>) -> Option<()> {
        let decl = self.uir.enum_decls[index].clone();
        let name = decl.name;
        let decl_id = self.sema.declaration_ids.enums[index];
        if decl.variants.is_empty() {
            self.sema.sink.emit(Diag::error(
                decl.name_span,
                DiagCode::EmptyEnum,
                format!(
                    "enum '{}' must declare at least one variant",
                    self.sema.pool.str(name)
                ),
            ));
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        let mut variants = Vec::with_capacity(decl.variants.len());
        let mut fields = Vec::new();
        let mut seen = Vec::with_capacity(decl.variants.len());
        let mut failed = false;
        for (variant_index, variant) in decl.variants.iter().enumerate() {
            let validated = self
                .validated_enum_variants
                .contains(&(decl_id, variant_index));
            if seen.contains(&variant.name) {
                if !validated {
                    self.sema.sink.emit(Diag::error(
                        variant.name_span,
                        DiagCode::DuplicateVariant,
                        format!(
                            "duplicate variant '{}' in enum '{}'",
                            self.sema.pool.str(variant.name),
                            self.sema.pool.str(name),
                        ),
                    ));
                }
                failed = true;
            } else {
                seen.push(variant.name);
            }
            let source_fields = variant
                .fields
                .iter()
                .map(|field| (field.name, field.type_expr, field.span))
                .collect::<Vec<_>>();
            let duplicate = self.reject_duplicate_fields(name, "enum", &source_fields, !validated);
            self.validated_enum_variants
                .insert((decl_id, variant_index));
            let (resolved, payload_failed) = if duplicate {
                (Vec::new(), false)
            } else {
                self.resolve_fields((decl_id, variant_index), &source_fields, work)?
            };
            failed |= duplicate | payload_failed;
            fields.extend(resolved.iter().copied());
            variants.push(EnumVariantDef {
                name: variant.name,
                kind: variant.kind,
                fields: resolved
                    .into_iter()
                    .map(|(field, ty, _)| (field, ty))
                    .collect(),
            });
        }
        if failed {
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        if decl.attrs.derive_eq {
            self.check_derive_eq(name, fields.iter().copied());
        }
        let declared = self.sema.enum_types[&name];
        let ty = self.sema.pool.define_enum(
            declared,
            name,
            &variants,
            StructFlags {
                derive_eq: decl.attrs.derive_eq,
                repr_c: false,
            },
        );
        self.sema.enum_types.insert(name, ty);
        self.sema.defined_layouts.insert(ty);
        self.set_state(decl_id, DefState::Defined);
        for (_, field_ty, span) in fields {
            if self.sema.pool.is_view(field_ty) {
                self.sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ViewFieldType,
                    format!(
                        "enum payload fields must be owned values; '{}' is a projection (Rule 6)",
                        self.sema.pool.display(field_ty)
                    ),
                ));
            }
        }
        Some(())
    }

    fn define_error(&mut self, index: usize, work: &mut Vec<DeclId>) -> Option<()> {
        let decl = self.uir.error_decls[index].clone();
        let name = decl.name;
        let decl_id = self.sema.declaration_ids.errors[index];
        let mut seen = Vec::with_capacity(decl.payload.fields.len());
        let mut failed = false;
        for field in &decl.payload.fields {
            if seen.contains(&field.name) {
                self.sema.sink.emit(Diag::error(
                    field.span,
                    DiagCode::DuplicateStructField,
                    format!(
                        "field '{}' is specified more than once in error '{}'",
                        self.sema.pool.str(field.name),
                        self.sema.pool.str(name),
                    ),
                ));
                failed = true;
            } else {
                seen.push(field.name);
            }
        }
        let source_fields = decl
            .payload
            .fields
            .iter()
            .map(|field| (field.name, field.type_expr, field.span))
            .collect::<Vec<_>>();
        if failed {
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        let (fields, failed) = self.resolve_fields((decl_id, 0), &source_fields, work)?;
        if failed {
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        let declared = self.sema.error_types[&name];
        let ty = self.sema.pool.define_error(
            declared,
            EnumVariantDef {
                name,
                kind: decl.payload.kind,
                fields: fields.iter().map(|&(field, ty, _)| (field, ty)).collect(),
            },
        );
        self.sema.error_types.insert(name, ty);
        self.sema.defined_layouts.insert(ty);
        self.set_state(decl_id, DefState::Defined);
        for (_, field_ty, span) in fields {
            if self.sema.pool.is_view(field_ty) {
                self.sema.sink.emit(Diag::error(
                    span,
                    DiagCode::ViewFieldType,
                    format!(
                        "error payload fields must be owned values; '{}' is a projection (Rule 6)",
                        self.sema.pool.display(field_ty)
                    ),
                ));
            }
        }
        Some(())
    }

    fn define_error_family(&mut self, index: usize, work: &mut Vec<DeclId>) -> Option<()> {
        let name = self.uir.error_families[index].name;
        let decl_id = self.sema.declaration_ids.error_families[index];
        if self.accepted_family_members[index].is_empty() {
            self.set_state(decl_id, DefState::Failed);
            return Some(());
        }
        let mut defined = true;
        for member_index in 0..self.accepted_family_members[index].len() {
            let member = self.accepted_family_members[index][member_index];
            match self
                .state(member)
                .expect("nominal state must be registered")
            {
                DefState::Pending => {
                    work.push(member);
                    return None;
                }
                DefState::InProgress => {
                    let member_name = self.entry(member).name(self.uir);
                    self.sema.sink.emit(Diag::error(
                        self.uir.error_families[index].name_span,
                        DiagCode::InfiniteSize,
                        format!(
                            "error set '{}' cannot contain itself by value: member '{}' has type '{}', which would make its size infinite",
                            self.sema.pool.str(name),
                            self.sema.pool.str(member_name),
                            self.sema.pool.str(member_name),
                        ),
                    ));
                    self.set_state(decl_id, DefState::Failed);
                    return Some(());
                }
                DefState::Defined => {}
                DefState::Failed => defined = false,
            }
        }
        if defined {
            let member_types = self.accepted_family_members[index]
                .iter()
                .map(|member| {
                    self.sema
                        .pool
                        .nominal_type(*member)
                        .expect("defined error member must have a nominal type")
                })
                .collect::<Vec<_>>();
            let family_type = self.sema.pool.error_family(decl_id, &member_types);
            self.sema.error_family_types.insert(name, family_type);
            self.sema.error_families.insert(name, member_types);
        }
        self.set_state(
            decl_id,
            if defined {
                DefState::Defined
            } else {
                DefState::Failed
            },
        );
        Some(())
    }
}

fn named_refs_in(sema: &Sema<'_>, id: TypeExprId, out: &mut Vec<(StringId, bool, Span)>) {
    let mut pending = vec![id];
    while let Some(id) = pending.pop() {
        let expr = sema.type_exprs.type_expr(id);
        match expr.kind {
            UirTypeExprKind::Name { name, is_view } => out.push((name, is_view, expr.span)),
            UirTypeExprKind::Anon { fields } => {
                for &(_, field) in sema.type_exprs.type_field_list(fields).iter().rev() {
                    pending.push(field);
                }
            }
            UirTypeExprKind::Positional(elements) => {
                for &element in sema.type_exprs.type_expr_list(elements).iter().rev() {
                    pending.push(element);
                }
            }
            UirTypeExprKind::ErrorUnion {
                error_set, success, ..
            } => {
                pending.push(success);
                for &member in sema.type_exprs.type_expr_list(error_set).iter().rev() {
                    pending.push(member);
                }
            }
        }
    }
}

impl Sema<'_> {
    fn is_primitive(&self, name: StringId) -> bool {
        let names = &self.type_names;
        name == names.int
            || name == names.str_
            || name == names.strview
            || name == names.bytes
            || name == names.bytesview
            || name == names.bool_
            || name == names.float
    }

    fn cached_type_expr(&self, id: TypeExprId, cache_slot: usize) -> Option<TypeId> {
        self.type_expr_cache
            .as_ref()?
            .get(id.index())?
            .get(cache_slot)
            .copied()
            .flatten()
    }

    fn cache_type_expr(&mut self, id: TypeExprId, cache_slot: usize, resolved: TypeId) {
        if let Some(cache) = &mut self.type_expr_cache {
            cache[id.index()][cache_slot] = Some(resolved);
        }
    }

    fn ensure_type_expr_cache(&mut self) {
        if self.type_expr_cache.is_none() {
            self.type_expr_cache = Some(vec![[None, None]; self.type_exprs.len()]);
        }
    }

    fn resolve_named_type_expr(
        &mut self,
        name: StringId,
        is_view: bool,
        span: Span,
        allow_inferred: bool,
    ) -> TypeId {
        if is_view {
            return self.resolve_type_name(name, true, span);
        }
        if allow_inferred && name == self.type_names.void {
            self.pool.void()
        } else if allow_inferred && name == self.type_names.never {
            self.pool.never()
        } else {
            self.resolve_type_name(name, false, span)
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn resolve_type_expr(&mut self, id: TypeExprId, allow_inferred: bool) -> TypeId {
        let cache_slot = usize::from(allow_inferred);
        if let Some(resolved) = self.cached_type_expr(id, cache_slot) {
            return resolved;
        }
        let expr = self.type_exprs.type_expr(id);
        if let UirTypeExprKind::Name { name, is_view } = expr.kind {
            let resolved = self.resolve_named_type_expr(name, is_view, expr.span, allow_inferred);
            if self.pool.is_error(resolved) {
                self.ensure_type_expr_cache();
            }
            self.cache_type_expr(id, cache_slot, resolved);
            return resolved;
        }
        self.ensure_type_expr_cache();

        enum Task {
            Enter(TypeExprId, bool),
            EnterSuccess(TypeExprId),
            CheckField(TypeExprId),
            CheckErrorMember(TypeExprId),
            FinishSuccess(TypeExprId),
            Finish(TypeExprId, bool),
        }

        let mut tasks = vec![Task::Enter(id, allow_inferred)];
        let mut results = Vec::new();
        while let Some(task) = tasks.pop() {
            match task {
                Task::Enter(id, allow_inferred) => {
                    let cache_slot = usize::from(allow_inferred);
                    if let Some(resolved) = self.cached_type_expr(id, cache_slot) {
                        results.push(resolved);
                        continue;
                    }
                    let expr = self.type_exprs.type_expr(id);
                    match expr.kind {
                        UirTypeExprKind::Name { name, is_view } => {
                            let resolved = self.resolve_named_type_expr(
                                name,
                                is_view,
                                expr.span,
                                allow_inferred,
                            );
                            self.cache_type_expr(id, cache_slot, resolved);
                            results.push(resolved);
                        }
                        UirTypeExprKind::Anon { fields } => {
                            tasks.push(Task::Finish(id, allow_inferred));
                            for &(_, field) in self.type_exprs.type_field_list(fields).iter().rev()
                            {
                                tasks.push(Task::CheckField(field));
                                tasks.push(Task::Enter(field, false));
                            }
                        }
                        UirTypeExprKind::Positional(elements) => {
                            tasks.push(Task::Finish(id, allow_inferred));
                            for &element in self.type_exprs.type_expr_list(elements).iter().rev() {
                                tasks.push(Task::CheckField(element));
                                tasks.push(Task::Enter(element, false));
                            }
                        }
                        UirTypeExprKind::ErrorUnion {
                            error_set,
                            success,
                            inferred,
                        } => {
                            if inferred && !allow_inferred {
                                self.emit_inferred_type(expr.span);
                                let resolved = self.pool.error_type();
                                self.cache_type_expr(id, cache_slot, resolved);
                                results.push(resolved);
                                continue;
                            }
                            if !inferred && self.type_exprs.type_expr_list(error_set).is_empty() {
                                self.emit_empty_union(expr.span);
                                let resolved = self.pool.error_type();
                                self.cache_type_expr(id, cache_slot, resolved);
                                results.push(resolved);
                                continue;
                            }
                            tasks.push(Task::Finish(id, allow_inferred));
                            tasks.push(Task::EnterSuccess(success));
                            if !inferred {
                                for &member in
                                    self.type_exprs.type_expr_list(error_set).iter().rev()
                                {
                                    tasks.push(Task::CheckErrorMember(member));
                                    tasks.push(Task::Enter(member, false));
                                }
                            }
                        }
                    }
                }
                Task::EnterSuccess(id) => {
                    let expr = self.type_exprs.type_expr(id);
                    match expr.kind {
                        UirTypeExprKind::Name {
                            name,
                            is_view: false,
                        } if name == self.type_names.void => results.push(self.pool.void()),
                        UirTypeExprKind::Name {
                            name,
                            is_view: false,
                        } if name == self.type_names.never => {
                            self.emit_never_success(expr.span);
                            results.push(self.pool.error_type());
                        }
                        _ => {
                            tasks.push(Task::FinishSuccess(id));
                            tasks.push(Task::Enter(id, false));
                        }
                    }
                }
                Task::CheckField(id) => {
                    let ty = *results.last().expect("field type resolved before checking");
                    if self.pool.is_view(ty) {
                        self.emit_view_field(self.type_exprs.type_expr(id).span, ty);
                    }
                }
                Task::CheckErrorMember(id) => {
                    let ty = *results
                        .last()
                        .expect("error member resolved before checking");
                    if !self.pool.is_error(ty)
                        && !matches!(
                            self.pool.kind(ty),
                            TypeKind::DeclaredError | TypeKind::ErrorSet
                        )
                    {
                        self.emit_error_member(self.type_exprs.type_expr(id).span);
                    }
                }
                Task::FinishSuccess(id) => {
                    let success = results
                        .pop()
                        .expect("success type resolved before checking");
                    let resolved = self.validate_error_union_success(id, success);
                    results.push(resolved);
                }
                Task::Finish(id, allow_inferred) => {
                    let cache_slot = usize::from(allow_inferred);
                    let expr = self.type_exprs.type_expr(id);
                    let resolved = match expr.kind {
                        UirTypeExprKind::Anon { fields } => {
                            let values = results.split_off(
                                results.len() - self.type_exprs.type_field_list(fields).len(),
                            );
                            let fields = self
                                .type_exprs
                                .type_field_list(fields)
                                .iter()
                                .zip(values)
                                .map(|(&(name, id), ty)| (name, id, ty))
                                .collect::<Vec<_>>();
                            self.resolve_anon_fields(&fields)
                        }
                        UirTypeExprKind::Positional(elements) => {
                            let values = results.split_off(
                                results.len() - self.type_exprs.type_expr_list(elements).len(),
                            );
                            let fields = self
                                .type_exprs
                                .type_expr_list(elements)
                                .iter()
                                .copied()
                                .zip(values)
                                .enumerate()
                                .map(|(index, (id, ty))| {
                                    (self.pool.intern_str(&index.to_string()), id, ty)
                                })
                                .collect::<Vec<_>>();
                            self.resolve_anon_fields(&fields)
                        }
                        UirTypeExprKind::ErrorUnion {
                            error_set,
                            inferred,
                            ..
                        } => {
                            let success = results.pop().expect("union success resolved last");
                            let members = if inferred {
                                Vec::new()
                            } else {
                                results.split_off(
                                    results.len() - self.type_exprs.type_expr_list(error_set).len(),
                                )
                            };
                            let error_set = self.type_exprs.type_expr_list(error_set).to_vec();
                            self.resolve_error_union(&error_set, members, success, inferred)
                        }
                        UirTypeExprKind::Name { .. } => unreachable!("names finish during entry"),
                    };
                    self.cache_type_expr(id, cache_slot, resolved);
                    results.push(resolved);
                }
            }
        }
        results.pop().expect("root type expression must resolve")
    }

    fn resolve_type_name(&mut self, name: StringId, is_view: bool, span: Span) -> TypeId {
        if is_view {
            let message = if name == self.type_names.str_ {
                "`&str` was renamed to `strview` (final spec Q5)".to_string()
            } else {
                format!(
                    "unknown view type: '&{}' (view types are named: `strview`)",
                    self.pool.str(name)
                )
            };
            self.sink
                .emit(Diag::error(span, DiagCode::UnknownType, message));
            return self.pool.error_type();
        }
        let names = &self.type_names;
        if name == names.int {
            self.pool.int()
        } else if name == names.str_ {
            self.pool.str_()
        } else if name == names.strview {
            self.pool.str_view()
        } else if name == names.bytes {
            self.pool.bytes()
        } else if name == names.bytesview {
            self.pool.bytes_view()
        } else if name == names.bool_ {
            self.pool.bool_()
        } else if name == names.float {
            self.pool.float()
        } else if let Some(&ty) = self.struct_types.get(&name) {
            ty
        } else if let Some(&ty) = self.enum_types.get(&name) {
            ty
        } else if let Some(ty) = error_type(self, name) {
            ty
        } else if self.failed_error_families.contains(&name) {
            self.pool.error_type()
        } else if let Some(&ty) = self.error_family_types.get(&name) {
            ty
        } else if let Some(members) = self.error_families.get(&name).cloned() {
            if members.iter().all(|&member| self.type_has_layout(member)) {
                self.pool.error_set(&members)
            } else {
                self.pool.error_type()
            }
        } else {
            let qualified = self.pool.str(name).to_string();
            if let Some((root, member)) = qualified.split_once('.') {
                let root_id = self.pool.intern_str(root);
                if let Some(source_members) = self.error_family_members.get(&root_id).cloned() {
                    let available = source_members
                        .iter()
                        .map(|name| format!("'{}'", self.pool.str(*name)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.sink.emit(Diag::error(
                        span,
                        DiagCode::UnknownVariant,
                        format!(
                            "error family '{root}' has no member '{member}' (members: {available})"
                        ),
                    ));
                    return self.pool.error_type();
                }
            }
            self.sink.emit(Diag::error(
                span,
                DiagCode::UnknownType,
                format!("unknown type: '{}'", self.pool.str(name)),
            ));
            self.pool.error_type()
        }
    }

    fn emit_inferred_type(&mut self, span: Span) {
        self.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            "inferred error unions are only valid in function-return position",
        ));
    }

    fn emit_empty_union(&mut self, span: Span) {
        self.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            "an explicit error union must contain at least one error",
        ));
    }

    fn emit_never_success(&mut self, span: Span) {
        self.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            "error union success type cannot be 'never'",
        ));
    }

    fn emit_view_field(&mut self, span: Span, ty: TypeId) {
        self.sink.emit(Diag::error(
            span,
            DiagCode::ViewFieldType,
            format!(
                "struct fields must be owned values; '{}' is a projection (Rule 6)",
                self.pool.display(ty)
            ),
        ));
    }

    fn emit_error_member(&mut self, span: Span) {
        self.sink.emit(Diag::error(
            span,
            DiagCode::TypeMismatch,
            "error union members must be declared errors or error sets",
        ));
    }

    fn resolve_anon_fields(&mut self, fields: &[(StringId, TypeExprId, TypeId)]) -> TypeId {
        let mut seen = Vec::with_capacity(fields.len());
        let mut duplicate = false;
        for &(name, field, _) in fields {
            if seen.contains(&name) {
                self.sink.emit(Diag::error(
                    self.type_exprs.type_expr(field).span,
                    DiagCode::DuplicateStructField,
                    format!(
                        "field '{}' is specified more than once",
                        self.pool.str(name)
                    ),
                ));
                duplicate = true;
            } else {
                seen.push(name);
            }
        }
        if duplicate || fields.iter().any(|&(_, _, ty)| !self.type_has_layout(ty)) {
            return self.pool.error_type();
        }
        let pairs = fields
            .iter()
            .map(|&(name, _, ty)| (name, ty))
            .collect::<Vec<_>>();
        self.pool.anon_struct(&pairs)
    }

    fn resolve_error_union(
        &mut self,
        error_set: &[TypeExprId],
        resolved_members: Vec<TypeId>,
        success: TypeId,
        inferred: bool,
    ) -> TypeId {
        if inferred {
            if self.pool.is_error(success) {
                return self.pool.error_type();
            }
            return self.pool.inferred_error_union(success);
        }

        let single_error_set_input = resolved_members.len() == 1;
        let mut members = Vec::with_capacity(error_set.len());
        let mut family_error_set = None;
        let mut family_dependencies = Vec::new();
        let mut failed = false;
        for (input, ty) in error_set.iter().zip(resolved_members) {
            if self.pool.is_error(ty) {
                failed = true;
                continue;
            }
            match self.pool.kind(ty) {
                TypeKind::DeclaredError | TypeKind::ErrorSet => {
                    let expanded = self.pool.error_set_view(ty).members;
                    if expanded.iter().any(|&member| !self.type_has_layout(member)) {
                        failed = true;
                    }
                    if single_error_set_input
                        && matches!(self.pool.kind(ty), TypeKind::ErrorSet)
                        && self.pool.nominal_declaration(ty).is_some()
                    {
                        family_error_set = Some(ty);
                        continue;
                    }
                    if let UirTypeExprKind::Name {
                        name,
                        is_view: false,
                    } = self.type_exprs.type_expr(*input).kind
                        && self.error_family_types.get(&name) == Some(&ty)
                    {
                        let declaration = self
                            .pool
                            .nominal_declaration(ty)
                            .expect("resolved error family must have a declaration");
                        family_dependencies.push(ryo_core::types::ErrorFamilyDependency {
                            declaration,
                            revision: ty,
                            members: expanded.clone(),
                        });
                    }
                    members.extend(expanded);
                }
                _ => failed = true,
            }
        }
        if failed || self.pool.is_error(success) {
            return self.pool.error_type();
        }
        let error_set = family_error_set.unwrap_or_else(|| {
            self.pool
                .error_set_with_dependencies(&members, family_dependencies)
        });
        self.pool.error_union(error_set, success)
    }

    fn validate_error_union_success(&mut self, id: TypeExprId, success: TypeId) -> TypeId {
        if self.pool.is_error(success) {
            return success;
        }
        let invalid = match self.pool.kind(success) {
            TypeKind::Never => Some("error union success type cannot be 'never'"),
            TypeKind::View(_) => Some("error union success type must be owned, not a view"),
            TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion
            | TypeKind::InferredErrorUnion => {
                Some("error types, error sets, and error unions cannot be success types")
            }
            _ => None,
        };
        if let Some(message) = invalid {
            self.sink.emit(Diag::error(
                self.type_exprs.type_expr(id).span,
                DiagCode::TypeMismatch,
                message,
            ));
            return self.pool.error_type();
        }
        if !self.type_has_layout(success) {
            return self.pool.error_type();
        }
        success
    }

    fn type_has_layout(&self, ty: TypeId) -> bool {
        match self.pool.kind(ty) {
            TypeKind::Error | TypeKind::Never | TypeKind::InferredErrorUnion => false,
            TypeKind::Struct => self.pool.is_defined_struct(ty),
            TypeKind::Enum | TypeKind::DeclaredError => self.defined_layouts.contains(&ty),
            _ => true,
        }
    }
}

#[cfg(test)]
mod identity_tests;
