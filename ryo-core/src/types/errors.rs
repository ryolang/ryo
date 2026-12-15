use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorSetView {
    pub members: Vec<TypeId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ErrorFamilyDependency {
    pub declaration: DeclId,
    pub revision: TypeId,
    pub members: Vec<TypeId>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ErrorUnionView {
    pub error_set: TypeId,
    pub success: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ErrorSetKey {
    members: Vec<TypeId>,
    families: Vec<ErrorFamilyDependency>,
}

#[cfg(test)]
thread_local! {
    static JOIN_PAIR_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_join_pair_visits() {
    JOIN_PAIR_VISITS.with(|visits| visits.set(0));
}

#[cfg(test)]
fn join_pair_visits() -> usize {
    JOIN_PAIR_VISITS.with(|visits| visits.get())
}

impl InternPool {
    fn push_error_item(&mut self, tag: Tag, data: u32) -> TypeId {
        let id = TypeId(
            u32::try_from(self.items.len())
                .expect("type pool overflow: more than u32::MAX types interned"),
        );
        self.items.push(Item { tag, data });
        id
    }

    pub fn declare_error(&mut self, decl: DeclId, _name: StringId) -> TypeId {
        if let Some(&id) = self.nominal_types.get(&decl) {
            assert!(
                matches!(self.items[id.0 as usize].tag, Tag::DeclaredError),
                "nominal declaration kind changed"
            );
            return id;
        }
        let id = self.push_error_item(Tag::DeclaredError, u32::MAX);
        self.record_nominal_declaration(id, decl);
        self.nominal_types.insert(decl, id);
        id
    }

    /// Install or revise an error payload. Changed metadata requires a
    /// current `id`; use the returned ID or `nominal_type` before another
    /// revision. Exact replay of an older ID is accepted.
    pub fn define_error(&mut self, id: TypeId, payload: EnumVariantDef) -> TypeId {
        let item = self.items[id.0 as usize];
        debug_assert!(matches!(item.tag, Tag::DeclaredError));
        self.define_enum_layout(
            id,
            payload.name,
            std::slice::from_ref(&payload),
            StructFlags::default(),
            false,
        )
    }

    fn canonical_error_members(&self, members: &[TypeId]) -> Vec<TypeId> {
        let mut canonical = members.to_vec();
        canonical.sort_unstable_by_key(|member| member.raw());
        canonical.dedup();
        for &member in &canonical {
            assert!(
                matches!(self.kind(member), TypeKind::DeclaredError),
                "error set members must be declared errors"
            );
        }
        canonical
    }

    fn write_error_set_layout(&mut self, id: TypeId, canonical: &[TypeId]) {
        let name = self.intern_str("");
        let variants: Vec<_> = canonical
            .iter()
            .map(|&member| {
                let view = self.enum_view(member);
                let variant = view
                    .variants()
                    .next()
                    .expect("declared error has one variant");
                EnumVariantDef {
                    name: variant.name,
                    kind: variant.kind,
                    fields: variant
                        .fields
                        .iter()
                        .map(|field| (field.name, field.ty))
                        .collect(),
                }
            })
            .collect();
        self.define_enum_layout(id, name, &variants, StructFlags::default(), true);
        let member_words: Vec<_> = canonical.iter().map(|member| member.raw()).collect();
        self.extra.extend_from_slice(&member_words);
    }

    fn new_error_set_layout(&mut self, canonical: &[TypeId]) -> TypeId {
        let id = self.push_error_item(Tag::ErrorSet, u32::MAX);
        self.write_error_set_layout(id, canonical);
        id
    }

    pub fn error_set(&mut self, members: &[TypeId]) -> TypeId {
        self.error_set_with_dependencies(members, Vec::new())
    }

    pub fn error_set_with_dependencies(
        &mut self,
        members: &[TypeId],
        mut families: Vec<ErrorFamilyDependency>,
    ) -> TypeId {
        let canonical = self.canonical_error_members(members);
        for dependency in &mut families {
            dependency.members = self.canonical_error_members(&dependency.members);
            assert!(
                self.checked_kind(dependency.revision) == Some(TypeKind::ErrorSet)
                    && self.nominal_declaration(dependency.revision)
                        == Some(dependency.declaration)
                    && self.error_set_view(dependency.revision).members == dependency.members,
                "error family dependency snapshot does not match its revision"
            );
        }
        families.sort_unstable_by_key(|dependency| dependency.declaration.raw_parts());
        families.dedup();
        assert!(
            families.windows(2).all(|pair| {
                pair[0].declaration != pair[1].declaration
                    && pair[0].declaration.raw_parts() < pair[1].declaration.raw_parts()
            }),
            "conflicting error family dependency snapshots"
        );
        assert!(
            families.iter().all(|dependency| {
                dependency
                    .members
                    .iter()
                    .all(|member| canonical.contains(member))
            }),
            "error family dependency members must be contained in the error set"
        );
        if canonical.len() == 1 && families.is_empty() {
            return canonical[0];
        }
        let key = ErrorSetKey {
            members: canonical,
            families,
        };
        if let Some(&id) = self.error_sets.get(&key) {
            return id;
        }

        let id = if key.members.is_empty() {
            let name = self.intern_str("");
            let data = u32::try_from(self.extra.len())
                .expect("extra arena overflow: more than u32::MAX u32 entries");
            let fields_base = u32::try_from(self.enum_fields.len()).expect("enum fields overflow");
            self.extra.extend_from_slice(&[
                name.raw(),
                0,
                0,
                0,
                StructFlags::default().pack(true),
                fields_base,
            ]);
            self.push_error_item(Tag::ErrorSet, data)
        } else {
            self.new_error_set_layout(&key.members)
        };
        if !key.families.is_empty() {
            self.error_set_families.insert(id, key.families.clone());
        }
        self.error_sets.insert(key, id);
        id
    }

    /// Resolve a named family with declaration-specific revision identity.
    /// Structural error-set interning remains independent of family revisions.
    pub fn error_family(&mut self, decl: DeclId, members: &[TypeId]) -> TypeId {
        let canonical = self.canonical_error_members(members);
        assert!(!canonical.is_empty(), "error family needs a member");
        if let Some(&id) = self.nominal_types.get(&decl) {
            assert!(
                matches!(self.items[id.0 as usize].tag, Tag::ErrorSet),
                "nominal declaration kind changed"
            );
            if self.error_set_view(id).members == canonical {
                return id;
            }
            let id = self.fresh_nominal_type(id);
            self.write_error_set_layout(id, &canonical);
            self.publish_nominal_type(id);
            return id;
        }
        let id = self.new_error_set_layout(&canonical);
        self.record_nominal_declaration(id, decl);
        self.nominal_types.insert(decl, id);
        id
    }

    pub fn error_family_dependencies(&self, id: TypeId) -> &[ErrorFamilyDependency] {
        self.error_set_families.get(&id).map_or(&[], Vec::as_slice)
    }

    pub fn error_union(&mut self, error_set: TypeId, success: TypeId) -> TypeId {
        assert!(
            matches!(
                self.kind(error_set),
                TypeKind::DeclaredError | TypeKind::ErrorSet
            ),
            "error union requires an error set"
        );
        if let Some(&id) = self.error_unions.get(&(error_set, success)) {
            return id;
        }

        let name = self.intern_str("");
        let ok = self.intern_str("Ok");
        let err = self.intern_str("Err");
        let field = self.intern_str("0");
        let variants = [
            EnumVariantDef {
                name: ok,
                kind: VariantKind::Tuple,
                fields: vec![(field, success)],
            },
            EnumVariantDef {
                name: err,
                kind: VariantKind::Tuple,
                fields: vec![(field, error_set)],
            },
        ];
        let id = self.push_error_item(Tag::ErrorUnion, u32::MAX);
        self.define_enum_layout(id, name, &variants, StructFlags::default(), false);
        self.error_unions.insert((error_set, success), id);
        id
    }

    fn direct_error_family_dependency(&self, ty: TypeId) -> Option<ErrorFamilyDependency> {
        (self.kind(ty) == TypeKind::ErrorSet)
            .then(|| {
                self.nominal_declaration(ty)
                    .map(|declaration| ErrorFamilyDependency {
                        declaration,
                        revision: ty,
                        members: self.error_set_view(ty).members,
                    })
            })
            .flatten()
    }

    fn record_family_revision(
        family_revisions: &mut std::collections::HashMap<DeclId, TypeId>,
        dependency: &ErrorFamilyDependency,
    ) -> Option<()> {
        if let Some(&revision) = family_revisions.get(&dependency.declaration) {
            if revision != dependency.revision {
                return None;
            }
        } else {
            family_revisions.insert(dependency.declaration, dependency.revision);
        }
        Some(())
    }

    fn join_error_set(
        &mut self,
        a: TypeId,
        b: TypeId,
        family_revisions: &mut std::collections::HashMap<DeclId, TypeId>,
    ) -> Option<TypeId> {
        let members = self.error_set_view(a).members;
        if members != self.error_set_view(b).members {
            return None;
        }
        let mut dependencies = self.error_family_dependencies(a).to_vec();
        dependencies.extend(self.direct_error_family_dependency(a));
        let mut other = self.error_family_dependencies(b).to_vec();
        other.extend(self.direct_error_family_dependency(b));
        for dependency in dependencies.iter().chain(&other) {
            Self::record_family_revision(family_revisions, dependency)?;
        }
        for dependency in other {
            if let Some(existing) = dependencies
                .iter()
                .find(|existing| existing.declaration == dependency.declaration)
            {
                if *existing != dependency {
                    return None;
                }
            } else {
                dependencies.push(dependency);
            }
        }
        Some(self.error_set_with_dependencies(&members, dependencies))
    }

    /// Join representation-compatible types without dropping family
    /// dependencies from either input. Conflicting revisions return `None`.
    pub fn join_compatible(&mut self, a: TypeId, b: TypeId) -> Option<TypeId> {
        enum Task {
            Enter(TypeId, TypeId),
            Inspect(TypeId),
            FinishUnion(TypeId, TypeId),
            FinishAnon(Vec<StringId>, TypeId, TypeId),
        }

        if a == b {
            return Some(a);
        }
        let mut tasks = vec![Task::Enter(a, b)];
        let mut results = Vec::new();
        let mut cache = std::collections::HashMap::new();
        let mut inspected = std::collections::HashSet::new();
        let mut family_revisions = std::collections::HashMap::new();
        while let Some(task) = tasks.pop() {
            match task {
                Task::Enter(a, b) => {
                    if let Some(&result) = cache.get(&(a, b)) {
                        let ty = result?;
                        results.push(ty);
                        continue;
                    }
                    #[cfg(test)]
                    JOIN_PAIR_VISITS.with(|visits| visits.set(visits.get() + 1));
                    if self.is_error(b) || self.is_never(b) {
                        cache.insert((a, b), Some(a));
                        results.push(a);
                        tasks.push(Task::Inspect(a));
                        continue;
                    }
                    if self.is_error(a) || self.is_never(a) {
                        cache.insert((a, b), Some(b));
                        results.push(b);
                        tasks.push(Task::Inspect(b));
                        continue;
                    }
                    if a == b {
                        cache.insert((a, b), Some(a));
                        results.push(a);
                        tasks.push(Task::Inspect(a));
                        continue;
                    }
                    match (self.kind(a), self.kind(b)) {
                        (
                            TypeKind::DeclaredError | TypeKind::ErrorSet,
                            TypeKind::DeclaredError | TypeKind::ErrorSet,
                        ) => {
                            let result = self.join_error_set(a, b, &mut family_revisions);
                            cache.insert((a, b), result);
                            results.push(result?);
                            tasks.push(Task::Inspect(a));
                            tasks.push(Task::Inspect(b));
                        }
                        (TypeKind::ErrorUnion, TypeKind::ErrorUnion) => {
                            let a_view = self.error_union_view(a);
                            let b_view = self.error_union_view(b);
                            tasks.push(Task::FinishUnion(a, b));
                            tasks.push(Task::Enter(a_view.error_set, b_view.error_set));
                            tasks.push(Task::Enter(a_view.success, b_view.success));
                        }
                        (TypeKind::AnonStruct, TypeKind::AnonStruct) => {
                            let a_view = self.struct_view(a);
                            let b_view = self.struct_view(b);
                            if a_view.fields.len() != b_view.fields.len()
                                || a_view
                                    .fields
                                    .iter()
                                    .zip(&b_view.fields)
                                    .any(|(a, b)| a.name != b.name)
                            {
                                cache.insert((a, b), None);
                                return None;
                            }
                            tasks.push(Task::FinishAnon(
                                a_view.fields.iter().map(|field| field.name).collect(),
                                a,
                                b,
                            ));
                            for (a, b) in a_view.fields.iter().zip(&b_view.fields).rev() {
                                tasks.push(Task::Enter(a.ty, b.ty));
                            }
                        }
                        _ => {
                            cache.insert((a, b), None);
                            return None;
                        }
                    }
                }
                Task::Inspect(ty) => {
                    if !inspected.insert(ty) {
                        continue;
                    }
                    for dependency in self.error_family_dependencies(ty) {
                        Self::record_family_revision(&mut family_revisions, dependency)?;
                    }
                    if let Some(dependency) = self.direct_error_family_dependency(ty) {
                        Self::record_family_revision(&mut family_revisions, &dependency)?;
                    }
                    match self.kind(ty) {
                        TypeKind::Struct if !self.is_defined_struct(ty) => {}
                        TypeKind::Struct | TypeKind::AnonStruct => {
                            for field in self.struct_view(ty).fields {
                                tasks.push(Task::Inspect(field.ty));
                            }
                        }
                        TypeKind::Enum | TypeKind::DeclaredError
                            if !self.is_defined_nominal(ty) => {}
                        TypeKind::Enum | TypeKind::DeclaredError | TypeKind::ErrorSet => {
                            for variant in self.enum_view(ty).variants() {
                                for field in variant.fields {
                                    tasks.push(Task::Inspect(field.ty));
                                }
                            }
                        }
                        TypeKind::ErrorUnion | TypeKind::InferredErrorUnion => {
                            let view = self.error_union_view(ty);
                            tasks.push(Task::Inspect(view.error_set));
                            tasks.push(Task::Inspect(view.success));
                        }
                        _ => {}
                    }
                }
                Task::FinishUnion(a, b) => {
                    let error_set = results.pop().expect("union error set resolved");
                    let success = results.pop().expect("union success resolved");
                    let joined = self.error_union(error_set, success);
                    cache.insert((a, b), Some(joined));
                    results.push(joined);
                }
                Task::FinishAnon(names, a, b) => {
                    let types = results.split_off(results.len() - names.len());
                    let fields = names.into_iter().zip(types).collect::<Vec<_>>();
                    let joined = self.anon_struct(&fields);
                    cache.insert((a, b), Some(joined));
                    results.push(joined);
                }
            }
        }
        results.pop()
    }

    pub fn inferred_error_union(&mut self, success: TypeId) -> TypeId {
        if let Some(&id) = self.inferred_error_unions.get(&success) {
            return id;
        }
        let error_set = self.error_set(&[]);
        let data = u32::try_from(self.extra.len())
            .expect("extra arena overflow: more than u32::MAX u32 entries");
        self.extra
            .extend_from_slice(&[error_set.raw(), success.raw()]);
        let id = self.push_error_item(Tag::InferredErrorUnion, data);
        self.inferred_error_unions.insert(success, id);
        id
    }

    pub fn error_set_view(&self, id: TypeId) -> ErrorSetView {
        let item = self.items[id.0 as usize];
        match item.tag {
            Tag::DeclaredError => ErrorSetView { members: vec![id] },
            Tag::ErrorSet => {
                let start = item.data as usize;
                let n = self.extra[start + 1] as usize;
                let mut cursor = start + 6;
                for _ in 0..n {
                    let n_fields = self.extra[cursor + 3] as usize;
                    cursor += 4 + 2 * n_fields;
                }
                let members = self.extra[cursor..cursor + n]
                    .iter()
                    .map(|&raw| TypeId::from_raw(raw))
                    .collect();
                ErrorSetView { members }
            }
            _ => unreachable!("error_set_view: not an error set"),
        }
    }

    pub fn error_union_view(&self, id: TypeId) -> ErrorUnionView {
        let item = self.items[id.0 as usize];
        match item.tag {
            Tag::ErrorUnion => {
                let view = self.enum_view(id);
                let mut variants = view.variants();
                let ok = variants.next().expect("error union has Ok variant");
                let err = variants.next().expect("error union has Err variant");
                ErrorUnionView {
                    error_set: err.fields[0].ty,
                    success: ok.fields[0].ty,
                }
            }
            Tag::InferredErrorUnion => {
                let start = item.data as usize;
                ErrorUnionView {
                    error_set: TypeId::from_raw(self.extra[start]),
                    success: TypeId::from_raw(self.extra[start + 1]),
                }
            }
            _ => unreachable!("error_union_view: not an error union"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::declaration::DeclId;

    fn error_with_fields(
        pool: &mut InternPool,
        decl: DeclId,
        name: &str,
        kind: VariantKind,
        fields: Vec<(StringId, TypeId)>,
    ) -> TypeId {
        let name = pool.intern_str(name);
        let id = pool.declare_error(decl, name);
        pool.define_error(id, EnumVariantDef { name, kind, fields });
        id
    }

    fn unit_error(pool: &mut InternPool, decl: DeclId, name: &str) -> TypeId {
        error_with_fields(pool, decl, name, VariantKind::Unit, vec![])
    }

    #[test]
    fn union_members_are_canonical_and_single_sets_collapse() {
        let mut pool = InternPool::new();
        let a = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let b = unit_error(&mut pool, DeclId::synthetic(1), "B");

        assert_eq!(pool.kind(a), TypeKind::DeclaredError);
        assert_ne!(a, pool.error_type());
        assert!(!pool.is_error(a));
        let a_name = pool.intern_str("A");
        assert_eq!(pool.declare_error(DeclId::synthetic(0), a_name), a);
        assert_eq!(pool.error_set(&[a]), a);
        assert_eq!(pool.error_set(&[a, a]), a);

        let ab = pool.error_set(&[a, b]);
        let ba = pool.error_set(&[b, a, a]);
        assert_eq!(ab, ba);
        assert_eq!(pool.kind(ab), TypeKind::ErrorSet);
        assert_eq!(pool.error_set_view(a).members, vec![a]);
        assert_eq!(pool.error_set_view(ab).members, vec![a, b]);

        let union = pool.error_union(ab, pool.int());
        let same_union = pool.error_union(ba, pool.int());
        assert_eq!(union, same_union);
        assert_eq!(pool.kind(union), TypeKind::ErrorUnion);
        let view = pool.error_union_view(union);
        assert_eq!(view.error_set, ab);
        assert_eq!(view.success, pool.int());

        let inferred = pool.inferred_error_union(pool.int());
        assert_eq!(inferred, pool.inferred_error_union(pool.int()));
        assert_eq!(pool.kind(inferred), TypeKind::InferredErrorUnion);
        assert_ne!(inferred, union);
        assert_eq!(pool.error_union_view(inferred).success, pool.int());
    }

    #[test]
    fn error_union_layout_has_ok_and_err_and_correct_drop_flags() {
        let mut pool = InternPool::new();
        let message = pool.intern_str("message");
        let str_ = pool.str_();
        let a = error_with_fields(
            &mut pool,
            DeclId::synthetic(0),
            "A",
            VariantKind::Named,
            vec![(message, str_)],
        );
        let union = pool.error_union(a, pool.str_());
        let ok = pool.intern_str("Ok");
        let err = pool.intern_str("Err");

        assert!(!pool.is_copy(a));
        assert!(pool.needs_drop(a));
        assert!(!pool.is_copy(union));
        assert!(pool.needs_drop(union));
        assert_eq!(pool.enum_view(a).len(), 1);
        assert_eq!(pool.size_align(union), (40, 8));
        let variants: Vec<_> = pool.enum_view(union).variants().collect();
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].name, ok);
        assert_eq!(variants[0].kind, VariantKind::Tuple);
        assert_eq!(variants[0].fields[0].ty, pool.str_());
        assert_eq!(variants[1].name, err);
        assert_eq!(variants[1].kind, VariantKind::Tuple);
        assert_eq!(variants[1].fields[0].ty, a);

        let b = unit_error(&mut pool, DeclId::synthetic(1), "B");
        let c = unit_error(&mut pool, DeclId::synthetic(2), "C");
        let copy_set = pool.error_set(&[b, c]);
        let copy_union = pool.error_union(copy_set, pool.int());
        assert_eq!(pool.enum_view(copy_set).len(), 2);
        assert!(pool.is_copy(copy_set));
        assert!(!pool.needs_drop(copy_set));
        assert!(pool.is_copy(copy_union));
        assert!(!pool.needs_drop(copy_union));
        assert_eq!(pool.size_align(copy_union), (16, 8));
    }

    #[test]
    fn inferred_empty_error_set_has_no_constructible_variant() {
        let mut pool = InternPool::new();
        let empty = pool.error_set(&[]);
        assert_eq!(pool.kind(empty), TypeKind::ErrorSet);
        assert!(pool.error_set_view(empty).members.is_empty());
        assert!(pool.enum_view(empty).is_empty());
        assert_eq!(pool.size_align(empty), (0, 0));
        assert!(!pool.needs_drop(empty));

        let union = pool.error_union(empty, pool.int());
        assert_eq!(pool.size_align(union), (16, 8));
        let variants: Vec<_> = pool.enum_view(union).variants().collect();
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].fields[0].ty, pool.int());
        assert_eq!(variants[1].fields[0].ty, empty);
        assert!(pool.enum_view(variants[1].fields[0].ty).is_empty());

        let inferred = pool.inferred_error_union(pool.int());
        let view = pool.error_union_view(inferred);
        assert_eq!(view.error_set, empty);
        assert_eq!(view.success, pool.int());
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pool.size_align(inferred)
            }))
            .is_err()
        );

        let void_union = pool.error_union(empty, pool.void());
        assert_eq!(pool.size_align(void_union), (4, 4));
    }
}

#[cfg(test)]
mod identity_tests {
    use super::super::*;
    use super::{join_pair_visits, reset_join_pair_visits};
    use crate::declaration::DeclId;

    fn unit_error(pool: &mut InternPool, decl: DeclId, name: &str) -> TypeId {
        let name = pool.intern_str(name);
        let id = pool.declare_error(decl, name);
        pool.define_error(
            id,
            EnumVariantDef {
                name,
                kind: VariantKind::Unit,
                fields: vec![],
            },
        )
    }

    #[test]
    fn error_set_keeps_same_named_distinct_declarations() {
        let mut pool = InternPool::new();
        let name = pool.intern_str("Failure");
        let first = pool.declare_error(DeclId::synthetic(0), name);
        pool.define_error(
            first,
            EnumVariantDef {
                name,
                kind: VariantKind::Unit,
                fields: vec![],
            },
        );
        let second = pool.declare_error(DeclId::synthetic(1), name);
        pool.define_error(
            second,
            EnumVariantDef {
                name,
                kind: VariantKind::Unit,
                fields: vec![],
            },
        );

        let set = pool.error_set(&[first, second]);

        assert_ne!(first, second);
        assert_eq!(pool.error_set_view(set).members, vec![first, second]);
        let variants: Vec<_> = pool.enum_view(set).variants().collect();
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].name, name);
        assert_eq!(variants[1].name, name);
    }

    #[test]
    fn family_registration_preserves_structural_set_identity() {
        let mut pool = InternPool::new();
        let first = unit_error(&mut pool, DeclId::synthetic(0), "First");
        let second = unit_error(&mut pool, DeclId::synthetic(1), "Second");
        let third = unit_error(&mut pool, DeclId::synthetic(2), "Third");
        let structural = pool.error_set(&[first, second]);

        let family = pool.error_family(DeclId::synthetic(10), &[first, second]);
        pool.error_family(DeclId::synthetic(10), &[first, second, third]);

        assert_ne!(family, structural);
        assert!(pool.compatible(structural, family));
        assert_eq!(pool.nominal_declaration(structural), None);
        assert_eq!(pool.error_set(&[first, second]), structural);
    }

    #[test]
    fn dependency_snapshots_are_canonical_and_preserve_singletons() {
        let mut pool = InternPool::new();
        let first = unit_error(&mut pool, DeclId::synthetic(0), "First");
        let second = unit_error(&mut pool, DeclId::synthetic(1), "Second");
        let family = DeclId::synthetic(10);

        let singleton_revision = pool.error_family(family, &[first]);
        let singleton = pool.error_set_with_dependencies(
            &[first],
            vec![ErrorFamilyDependency {
                declaration: family,
                revision: singleton_revision,
                members: vec![first],
            }],
        );
        assert_ne!(singleton, first);
        assert_eq!(
            pool.error_family_dependencies(singleton),
            &[ErrorFamilyDependency {
                declaration: family,
                revision: singleton_revision,
                members: vec![first],
            }]
        );
        assert_eq!(pool.error_set(&[first]), first);
        assert!(pool.error_family_dependencies(first).is_empty());

        let family_revision = pool.error_family(family, &[first, second]);
        let unordered = pool.error_set_with_dependencies(
            &[second, first],
            vec![ErrorFamilyDependency {
                declaration: family,
                revision: family_revision,
                members: vec![second, first],
            }],
        );
        let ordered = pool.error_set_with_dependencies(
            &[first, second],
            vec![ErrorFamilyDependency {
                declaration: family,
                revision: family_revision,
                members: vec![first, second],
            }],
        );
        assert_eq!(unordered, ordered);
        assert_eq!(
            pool.error_family_dependencies(unordered)[0].members,
            vec![first, second]
        );
    }

    #[test]
    fn conflicting_family_snapshots_are_rejected() {
        let mut pool = InternPool::new();
        let first = unit_error(&mut pool, DeclId::synthetic(0), "First");
        let second = unit_error(&mut pool, DeclId::synthetic(1), "Second");
        let family = DeclId::synthetic(10);
        let first_revision = pool.error_family(family, &[first]);
        let second_revision = pool.error_family(family, &[first, second]);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.error_set_with_dependencies(
                &[first, second],
                vec![
                    ErrorFamilyDependency {
                        declaration: family,
                        revision: first_revision,
                        members: vec![first],
                    },
                    ErrorFamilyDependency {
                        declaration: family,
                        revision: second_revision,
                        members: vec![first, second],
                    },
                ],
            );
        }));

        assert!(result.is_err());
    }

    #[test]
    fn family_snapshots_require_containment_and_allow_supersets() {
        let mut pool = InternPool::new();
        let first = unit_error(&mut pool, DeclId::synthetic(0), "First");
        let second = unit_error(&mut pool, DeclId::synthetic(1), "Second");
        let third = unit_error(&mut pool, DeclId::synthetic(2), "Third");
        let family = DeclId::synthetic(10);
        let revision = pool.error_family(family, &[first, second]);
        let dependency = ErrorFamilyDependency {
            declaration: family,
            revision,
            members: vec![first, second],
        };

        let missing_member = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.error_set_with_dependencies(&[first], vec![dependency.clone()]);
        }));
        assert!(missing_member.is_err());

        let wrong_snapshot = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.error_set_with_dependencies(
                &[first, second],
                vec![ErrorFamilyDependency {
                    declaration: family,
                    revision,
                    members: vec![first],
                }],
            );
        }));
        assert!(wrong_snapshot.is_err());

        let widened =
            pool.error_set_with_dependencies(&[first, second, third], vec![dependency.clone()]);
        assert_eq!(pool.error_family_dependencies(widened), &[dependency]);
    }

    #[test]
    fn family_snapshots_require_a_family_revision() {
        let mut pool = InternPool::new();
        let family = DeclId::synthetic(10);
        let name = pool.intern_str("NotASet");
        let revision = pool.declare_struct(family, name);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.error_set_with_dependencies(
                &[],
                vec![ErrorFamilyDependency {
                    declaration: family,
                    revision,
                    members: vec![],
                }],
            );
        }));

        assert!(result.is_err());
    }

    #[test]
    fn error_family_preserves_identity_and_revisions() {
        let mut pool = InternPool::new();
        let family = DeclId::synthetic(10);
        let other_family = DeclId::synthetic(11);
        let first_member = unit_error(&mut pool, DeclId::synthetic(0), "First");
        let second_member = unit_error(&mut pool, DeclId::synthetic(1), "Second");
        let third_member = unit_error(&mut pool, DeclId::synthetic(2), "Third");
        let members = [first_member, second_member];

        let singleton = pool.error_family(other_family, &[first_member]);
        assert_ne!(singleton, first_member);
        assert!(pool.compatible(singleton, first_member));
        assert_eq!(pool.nominal_type(other_family), Some(singleton));
        assert_eq!(pool.error_set(&[first_member]), first_member);

        let structural = pool.error_set(&members);
        let first = pool.error_family(family, &members);
        let replay = pool.error_family(family, &members);

        assert_eq!(replay, first);
        assert_ne!(first, structural);
        assert!(pool.compatible(first, structural));
        assert!(pool.is_defined_nominal(first));
        assert_eq!(pool.nominal_declaration(first), Some(family));
        assert_eq!(pool.error_set_view(first).members, members);
        assert_eq!(pool.error_set(&members), structural);

        let revised = pool.error_family(family, &[first_member, second_member, third_member]);

        assert_ne!(revised, first);
        assert_eq!(pool.nominal_declaration(first), Some(family));
        assert_eq!(pool.nominal_declaration(revised), Some(family));
        assert_eq!(pool.error_set_view(first).members, members);
        assert_eq!(
            pool.error_set_view(revised).members,
            vec![first_member, second_member, third_member]
        );
        assert_eq!(pool.error_set(&members), structural);
        assert_eq!(pool.nominal_type(family), Some(revised));
        assert_ne!(
            pool.error_set(&[first_member, second_member, third_member]),
            revised
        );
        assert_eq!(pool.error_set(&[first_member]), first_member);

        let singleton_revision = pool.error_family(family, &[first_member]);
        assert_ne!(singleton_revision, first_member);
        assert!(pool.compatible(singleton_revision, first_member));
        assert_eq!(pool.nominal_type(family), Some(singleton_revision));

        let reexpanded = pool.error_family(family, &members);
        assert_ne!(reexpanded, first);
        assert_eq!(pool.nominal_type(family), Some(reexpanded));
        assert_eq!(pool.error_set(&members), structural);
        assert_eq!(pool.nominal_declaration(first), Some(family));

        let independent = pool.error_family(other_family, &members);
        assert_ne!(independent, first);
        assert_ne!(independent, structural);
    }

    #[test]
    fn aggregate_join_rejects_cross_field_family_revision_conflicts() {
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let other_member = unit_error(&mut pool, DeclId::synthetic(1), "B");
        let family = DeclId::synthetic(10);
        let first_revision = pool.error_family(family, &[member]);
        pool.error_family(family, &[member, other_member]);
        let restored_revision = pool.error_family(family, &[member]);
        assert_ne!(first_revision, restored_revision);

        let left = pool.intern_str("left");
        let right = pool.intern_str("right");
        let a = pool.anon_struct(&[(left, first_revision), (right, member)]);
        let b = pool.anon_struct(&[(left, member), (right, restored_revision)]);
        assert_eq!(pool.join_compatible(a, b), None);

        let equal_family = pool.anon_struct(&[(left, first_revision), (right, restored_revision)]);
        assert_eq!(pool.join_compatible(a, equal_family), None);
        assert_eq!(pool.join_compatible(a, a), Some(a));

        let independent = pool.error_family(DeclId::synthetic(11), &[member]);
        let independent = pool.anon_struct(&[(left, first_revision), (right, independent)]);
        assert!(pool.join_compatible(a, independent).is_some());
    }

    #[test]
    fn passthrough_join_checks_retained_family_revisions() {
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let other_member = unit_error(&mut pool, DeclId::synthetic(1), "B");
        let family = DeclId::synthetic(10);
        let first_revision = pool.error_family(family, &[member]);
        pool.error_family(family, &[member, other_member]);
        let restored_revision = pool.error_family(family, &[member]);
        let left = pool.intern_str("left");
        let right = pool.intern_str("right");
        let conflicting = pool.anon_struct(&[(left, first_revision), (right, restored_revision)]);
        let consistent = pool.anon_struct(&[(left, first_revision), (right, first_revision)]);

        assert_eq!(pool.join_compatible(conflicting, pool.never()), None);
        assert_eq!(pool.join_compatible(pool.never(), conflicting), None);
        assert_eq!(pool.join_compatible(conflicting, pool.error_type()), None);
        assert_eq!(pool.join_compatible(pool.error_type(), conflicting), None);
        assert_eq!(
            pool.join_compatible(consistent, pool.never()),
            Some(consistent)
        );
        assert_eq!(
            pool.join_compatible(pool.never(), consistent),
            Some(consistent)
        );
        assert_eq!(
            pool.join_compatible(conflicting, conflicting),
            Some(conflicting)
        );
    }

    #[test]
    fn aggregate_join_checks_family_revisions_in_equal_nominal_fields() {
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let other_member = unit_error(&mut pool, DeclId::synthetic(1), "B");
        let family = DeclId::synthetic(10);
        let first_revision = pool.error_family(family, &[member]);
        pool.error_family(family, &[member, other_member]);
        let restored_revision = pool.error_family(family, &[member]);
        assert_ne!(first_revision, restored_revision);

        let value = pool.intern_str("value");
        let struct_name = pool.intern_str("Holder");
        let structure = pool.declare_struct(DeclId::synthetic(20), struct_name);
        pool.define_struct(
            structure,
            struct_name,
            &[(value, first_revision)],
            StructFlags::default(),
        );
        let enum_name = pool.intern_str("HolderEnum");
        let enumeration = pool.declare_enum(DeclId::synthetic(21), enum_name);
        let variant_name = pool.intern_str("Some");
        pool.define_enum(
            enumeration,
            enum_name,
            &[EnumVariantDef {
                name: variant_name,
                kind: VariantKind::Tuple,
                fields: vec![(value, first_revision)],
            }],
            StructFlags::default(),
        );
        let left = pool.intern_str("left");
        let right = pool.intern_str("right");
        for holder in [structure, enumeration] {
            let a = pool.anon_struct(&[(left, holder), (right, member)]);
            let b = pool.anon_struct(&[(left, holder), (right, restored_revision)]);
            assert_eq!(pool.join_compatible(a, b), None);

            let consistent = pool.anon_struct(&[(left, holder), (right, first_revision)]);
            assert!(pool.join_compatible(a, consistent).is_some());
        }
    }

    #[test]
    fn aggregate_join_checks_family_revisions_in_equal_error_payloads() {
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let other_member = unit_error(&mut pool, DeclId::synthetic(1), "B");
        let family = DeclId::synthetic(10);
        let first_revision = pool.error_family(family, &[member]);
        pool.error_family(family, &[member, other_member]);
        let restored_revision = pool.error_family(family, &[member]);
        assert_ne!(first_revision, restored_revision);

        let value = pool.intern_str("value");
        let error_name = pool.intern_str("Payload");
        let payload_error = pool.declare_error(DeclId::synthetic(2), error_name);
        pool.define_error(
            payload_error,
            EnumVariantDef {
                name: error_name,
                kind: VariantKind::Tuple,
                fields: vec![(value, first_revision)],
            },
        );
        let error_set = pool.error_set(&[payload_error, other_member]);
        let left = pool.intern_str("left");
        let right = pool.intern_str("right");
        for holder in [payload_error, error_set] {
            let a = pool.anon_struct(&[(left, holder), (right, member)]);
            let b = pool.anon_struct(&[(left, holder), (right, restored_revision)]);
            assert_eq!(pool.join_compatible(a, b), None);

            let consistent = pool.anon_struct(&[(left, holder), (right, first_revision)]);
            assert!(pool.join_compatible(a, consistent).is_some());
        }
    }

    #[test]
    fn aggregate_join_preserves_equal_nominal_child_ids() {
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let family = DeclId::synthetic(10);
        let revision = pool.error_family(family, &[member]);
        let left = pool.intern_str("left");
        let right = pool.intern_str("right");
        let a = pool.anon_struct(&[(left, revision), (right, member)]);
        let b = pool.anon_struct(&[(left, revision), (right, revision)]);

        let joined = pool
            .join_compatible(a, b)
            .expect("consistent family revisions");
        let fields = &pool.struct_view(joined).fields;
        assert_eq!(fields[0].ty, revision);
        assert_eq!(pool.nominal_declaration(fields[0].ty), Some(family));
        assert!(pool.compatible(fields[1].ty, revision));
    }

    #[test]
    fn deep_alias_struct_compatibility_uses_explicit_stack() {
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let family = pool.error_family(DeclId::synthetic(10), &[member]);
        let name = pool.intern_str("value");
        let mut a = family;
        let mut b = member;
        for _ in 0..10_000 {
            a = pool.anon_struct(&[(name, a)]);
            b = pool.anon_struct(&[(name, b)]);
        }

        assert!(pool.compatible(a, b));
        assert!(pool.join_compatible(a, b).is_some());
    }

    #[test]
    fn shared_alias_struct_compatibility_compares_each_pair_once() {
        reset_compatible_pair_visits();
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let family = pool.error_family(DeclId::synthetic(10), &[member]);
        let name = pool.intern_str("value");
        let mut a = family;
        let mut b = member;
        for _ in 0..24 {
            a = pool.anon_struct(&[(name, a), (name, a)]);
            b = pool.anon_struct(&[(name, b), (name, b)]);
        }

        assert!(pool.compatible(a, b));
        assert_eq!(compatible_pair_visits(), 25);
    }

    #[test]
    fn shared_alias_struct_join_reuses_completed_pairs() {
        reset_join_pair_visits();
        let mut pool = InternPool::new();
        let member = unit_error(&mut pool, DeclId::synthetic(0), "A");
        let family = pool.error_family(DeclId::synthetic(10), &[member]);
        let name = pool.intern_str("value");
        let mut a = family;
        let mut b = member;
        for _ in 0..24 {
            a = pool.anon_struct(&[(name, a), (name, a)]);
            b = pool.anon_struct(&[(name, b), (name, b)]);
        }

        assert!(pool.join_compatible(a, b).is_some());
        assert_eq!(join_pair_visits(), 25);
    }
}
