# Nominal Declaration Identity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Status:** Design approved; implementation pending

**Goal:** Give every nominal type a compilation-owned declaration identity and remove name-based nominal identity from the compiler.

**Architecture:** One `DeclarationTable` allocates function and nominal IDs in one context-global ID space. `InternPool` requires `DeclId`s for nominal types, and Sema keys resolution states and dependency progress by those IDs. Names remain lookup inputs and diagnostic labels.

**Tech Stack:** Rust, Cargo workspace, existing `ryo-core` arenas and maps, existing Sema and test infrastructure.

**Spec:** [Nominal declaration identity design](pipeline_migration.md#nominal-declaration-identity-design)

## Global Constraints

- Do not add syntax, language semantics, modules, generic instances, or dependencies.
- Do not retain a name-based nominal constructor or resolver fallback.
- Keep the existing crate boundaries and current diagnostic behavior.
- Keep the no-nominal path free of nominal resolver allocation.
- Treat `DeclId::index` as an opaque label, not a current-UIR body index.
- Run regression tests before each implementation step and commit only after the affected tests pass.
- Delete this temporary plan and its roadmap pointer when the implementation is complete.
- Do not push or create a pull request without explicit user approval.

## Review Focus

- A same-key UIR mutation can pair an old layout with new TIR. Task 1 pins canonical metadata conflicts and rollback.
- Different intern pools can assign different `StringId` values to identical source. Task 1 pins canonical replay through two pools.
- Equal nominal names across source revisions can select stale field or payload layouts. Task 2 pins fresh types and layouts for new revisions.
- Replaying an already-defined nominal type can redefine its layout and panic. Task 2 pins idempotent same-pool replay.
- An error family can resolve a same-named member from the wrong declaration. Task 3 pins member links and dependency progress by `DeclId`.

---

### Task 1: Unified Declaration Registration

**Files:**
- Modify: `ryo-core/src/declaration.rs`
- Modify: `ryo-core/src/compilation.rs`
- Modify: `ryo-frontend/src/sema/mod.rs`
- Modify: `ryo-frontend/src/sema/call.rs`
- Modify: `ryo-frontend/src/sema/tests_error_inference.rs`
- Modify: `ryo-frontend/src/pipeline.rs`
- Modify: `ryo-backend/src/codegen/tests.rs`

**Interfaces:**
- Consumes: validated `Uir`, its `InternPool`, and `CompilationContext` source revisions.
- Produces:
  - `DeclarationKind::{Function, Struct, Enum, Error, ErrorFamily}`.
  - `Declaration { id, kind, name, span, uir_index: Option<usize>, .. }`.
  - `DeclarationIds { functions, structs, enums, errors, error_families }`, with `Vec<DeclId>` fields.
  - `CompilationContext::register_declarations(&mut self, uir: &Uir, pool: &InternPool) -> Result<DeclarationIds, DeclarationError>`.
  - `CompilationContext::register_utf8_error(&mut self, pool: &InternPool) -> Result<DeclId, DeclarationError>`.
  - `DeclarationTable::function(&self, id: DeclId) -> Result<&Declaration, DeclarationError>`.
  - `DeclarationTable::len(&self) -> usize` for registration-count and lazy-intrinsic assertions.
  - `Sema` body lookup through `HashMap<DeclId, usize>` rather than direct declaration indices.

- [ ] **Step 1: Write failing registration tests**

Add tests in `ryo-core/src/declaration.rs` for mixed kinds, wrong-kind access, source-less independence, two-pool replay, metadata conflicts, and rollback. Use one function and one struct with UIR index zero to prove that their keys cannot collide.

```rust
assert_ne!(ids.functions[0], ids.structs[0]);
assert_eq!(table.get(ids.structs[0])?.kind, DeclarationKind::Struct);
assert!(table.function(ids.structs[0]).is_err());
assert_ne!(first_source_less.structs[0], second_source_less.structs[0]);
assert_eq!(first_pool_ids.structs, second_pool_ids.structs);
assert!(matches!(
    mutated_registration,
    Err(DeclarationError::ConflictingRegistration { .. })
));
assert_eq!(table_shape_before_conflict, table_shape_after_conflict);
assert_eq!(next_successful_id.index(), next_unused_index_before_conflict);
```

For the metadata conflict, clone a registered UIR and change only a struct field type from `int` to `str`. Keep its source, declaration name, and span unchanged. For two-pool replay, build equal declarations with independent pools and verify that canonical names and type expressions produce identical IDs.

- [ ] **Step 2: Run the registration tests and verify failure**

Run: `cargo test -p ryo-core declaration::tests`

Expected: compilation fails because `DeclarationKind`, `DeclarationIds`, and `register_declarations` do not exist.

- [ ] **Step 3: Implement unified atomic registration**

Replace the function-only entry model with `Declaration` and `DeclarationKind`. Include the kind in every registration key. Use `None` for the intrinsic UIR index and `Some(index)` for UIR-backed declarations.

Implement one staged batch for functions and nominal declarations. Allocate function IDs first, then nominal IDs in source order. Validate every source handle and every hashed name before mutation. Store canonical name bytes and a canonical nominal metadata fingerprint. Hash attributes, fields, variants, payload forms, family links, and type-expression structure by content. Use an iterative type-expression traversal and hash names by UTF-8 text. Reject changed metadata for an existing key.

Implement `register_utf8_error` through the same staging path with a reserved intrinsic key. Remove `register_functions` and migrate its callers to `register_declarations`. Store the full `DeclarationIds` in Sema for Task 2. Add an explicit `DeclId -> body slot` map to Sema and replace direct `DeclId::index` body accesses, including test accesses. Use `DeclarationTable::function` where a function is required.

- [ ] **Step 4: Run registration and caller tests**

Run: `cargo test -p ryo-core declaration::tests`
Expected: all declaration tests pass.

Run: `cargo test -p ryo-frontend declaration_identity_tests`
Expected: existing function identity and source-revision tests pass with the explicit body map.

Run: `cargo test -p ryo-backend codegen::tests`
Expected: declaration-derived symbol and validation tests pass.

- [ ] **Step 5: Commit unified registration**

```bash
git add ryo-core/src/declaration.rs ryo-core/src/compilation.rs ryo-frontend/src/sema/mod.rs ryo-frontend/src/sema/call.rs ryo-frontend/src/sema/tests_error_inference.rs ryo-frontend/src/pipeline.rs ryo-backend/src/codegen/tests.rs
git commit -m "feat: register all declaration identities (I-284)"
```

### Task 2: Declaration-Keyed Nominal Types

**Files:**
- Modify: `ryo-core/src/declaration.rs`
- Modify: `ryo-core/src/types.rs`
- Modify: `ryo-core/src/types/errors.rs`
- Modify: `ryo-core/src/types/tests.rs`
- Modify: `ryo-core/src/tir/tests.rs`
- Modify: `ryo-frontend/src/sema/resolution.rs`
- Modify: `ryo-frontend/src/sema/tests_match.rs`
- Modify: `ryo-frontend/src/ownership/tests/structs.rs`
- Modify: `ryo-frontend/src/ownership/tests/match_.rs`
- Create: `ryo-frontend/src/sema/nominal_identity_tests.rs`
- Modify: `ryo-frontend/src/sema/mod.rs`

**Interfaces:**
- Consumes: `DeclarationIds` and `register_utf8_error` from Task 1.
- Produces:
  - `DeclId::synthetic(index: u32) -> DeclId` for low-level fixtures, with `u32::MAX` reserved for `DeclId::NONE`.
  - `InternPool::declare_struct(decl: DeclId, name: StringId) -> TypeId`.
  - `InternPool::declare_enum(decl: DeclId, name: StringId) -> TypeId`.
  - `InternPool::declare_error(decl: DeclId, name: StringId) -> TypeId`.
  - `InternPool::nominal_type(decl: DeclId) -> Option<TypeId>`.
  - `InternPool::is_defined_nominal(id: TypeId) -> bool`.

- [ ] **Step 1: Write failing pool identity tests**

Use equal names with different synthetic IDs for each nominal kind. Repeat each constructor with the same ID and check idempotence. Check that one ID cannot change nominal kind.

```rust
let first = pool.declare_struct(DeclId::synthetic(0), point);
let second = pool.declare_struct(DeclId::synthetic(1), point);
assert_ne!(first, second);
assert_eq!(pool.declare_struct(DeclId::synthetic(0), point), first);
assert_eq!(pool.nominal_type(DeclId::synthetic(1)), Some(second));
```

Add equivalent enum and declared-error assertions. Replace every name-only test fixture with explicit synthetic IDs. Do not keep a name-based helper.

- [ ] **Step 2: Run pool tests and verify failure**

Run: `cargo test -p ryo-core types::`

Expected: compilation fails because the constructors require declaration IDs and the new lookup methods do not exist.

- [ ] **Step 3: Implement declaration-keyed interning**

Replace `struct_names`, `enum_names`, and `error_names` with one `HashMap<DeclId, TypeId>`. Reuse an existing type only when its tag matches the requested kind. Add `DeclId::synthetic`, `nominal_type`, and `is_defined_nominal`. Migrate all core and frontend fixtures to explicit IDs. Keep structural type interning unchanged.

- [ ] **Step 4: Run pool and fixture tests**

Run: `cargo test -p ryo-core types::`
Expected: all type and error-set tests pass.

Run: `cargo test -p ryo-core tir::tests`
Expected: enum payload and wire tests pass.

- [ ] **Step 5: Write failing Sema replay and revision tests**

In `nominal_identity_tests.rs`, analyze one UIR twice with the same context and pool. Use separate diagnostic sinks and require both runs to succeed without redefining a layout. Then replace the source with same-named struct, enum, and error declarations that have different payloads. Analyze the new revision through the same pool and require new types with the new layouts.

```rust
assert!(first_sink.is_empty(), "{first_sink:?}");
assert!(replay_sink.is_empty(), "{replay_sink:?}");
assert_eq!(first_ids, replay_ids);
assert_ne!(old_struct_type, new_struct_type);
assert_ne!(old_enum_type, new_enum_type);
assert_ne!(old_error_type, new_error_type);
assert_eq!(pool.struct_view(new_struct_type).fields[0].ty, pool.str_());
```

Add an intrinsic test that resolves `Utf8Error` twice and preserves its declaration and type IDs. Check that ordinary compilation without `Utf8Error` does not register the intrinsic.

- [ ] **Step 6: Run the Sema tests and verify failure**

Run: `cargo test -p ryo-frontend nominal_identity_tests`

Expected: compilation fails on the new Sema API, or replay fails because a layout is defined twice.

- [ ] **Step 7: Migrate Sema type construction and replay**

Pass the matching ID from `DeclarationIds` at every struct, enum, and declared-error constructor. Resolve `Utf8Error` lazily through `register_utf8_error`. On intrinsic registration failure, emit the established internal diagnostic and return the error sentinel.

When a constructor returns an existing nominal type with a completed layout, mark its resolver state defined and populate `defined_layouts` without calling the layout definition method again. Preserve pending states for undefined shells. Register the new test module in `sema/mod.rs`.

- [ ] **Step 8: Run nominal type tests**

Run: `cargo test -p ryo-frontend nominal_identity_tests`
Expected: replay, revision, and intrinsic tests pass.

Run: `cargo test -p ryo-frontend sema::tests_match`
Expected: manual declared-error fixtures and match behavior pass.

Run: `cargo test -p ryo-frontend ownership::tests`
Expected: struct and enum ownership fixtures pass.

- [ ] **Step 9: Commit declaration-keyed types**

```bash
git add ryo-core/src/declaration.rs ryo-core/src/types.rs ryo-core/src/types/errors.rs ryo-core/src/types/tests.rs ryo-core/src/tir/tests.rs ryo-frontend/src/sema ryo-frontend/src/ownership/tests/structs.rs ryo-frontend/src/ownership/tests/match_.rs
git commit -m "feat: key nominal types by declaration identity (I-284)"
```

### Task 3: Identity-Keyed Nominal Resolution

**Files:**
- Modify: `ryo-frontend/src/sema/resolution.rs`
- Modify: `ryo-frontend/src/sema/nominal_identity_tests.rs`
- Modify: `ryo-frontend/src/sema/tests_structs.rs`
- Modify: `ryo-frontend/src/sema/tests_enums.rs`
- Modify: `ryo-frontend/src/sema/tests_errors.rs`

**Interfaces:**
- Consumes: declaration-keyed `InternPool::nominal_type` and the IDs stored in each accepted nominal entry.
- Produces: `NominalEntry` variants carrying `(DeclId, usize)`, plus resolver states, dependencies, field progress, cycle records, variant validation, and family member links keyed by `DeclId`.

- [ ] **Step 1: Write failing family and resolver identity tests**

Recompile an error family and a same-named member through a new source revision with a changed payload. Require the new family member set to contain the new member type and exclude the old type. Preserve duplicate-member and first-wins diagnostics.

```rust
assert!(new_members.contains(&new_member_type));
assert!(!new_members.contains(&old_member_type));
assert_eq!(new_payload_type, pool.str_());
assert_eq!(count_code(&duplicate_diags, DiagCode::DuplicateVariant), 1);
```

Add a resolver test proving that each `FieldProgress` and cycle record belongs to the expected `DeclId`, including a self-reference followed by a forward reference.

- [ ] **Step 2: Run resolver tests and verify failure**

Run: `cargo test -p ryo-frontend nominal_identity_tests`

Expected: the new assertions fail because family links and resolver progress still use names.

- [ ] **Step 3: Migrate resolver identity**

Add the declaration ID to every `NominalEntry` variant. Keep `entries: HashMap<StringId, NominalEntry>` only for initial source lookup. Change `states`, `field_progress`, `cycle_diagnostics`, and `validated_enum_variants` to declaration keys. Store accepted family members as `Vec<DeclId>` and obtain their types through `InternPool::nominal_type`.

Change `dependency_order`, `nominal_dependencies`, `define`, and resume frames to carry `DeclId`. Resolve source names to entries once, then follow IDs through the dependency graph. Preserve iterative traversal, source-order diagnostics, duplicate handling, cycle suppression, and the existing field cursor behavior.

- [ ] **Step 4: Run resolver and regression tests**

Run: `cargo test -p ryo-frontend nominal_identity_tests`
Expected: identity and family revision tests pass.

Run: `cargo test -p ryo-frontend sema::tests_structs sema::tests_enums sema::tests_errors`
Expected: existing layout, duplicate, cycle, and error-family behavior passes. If Cargo accepts only one filter, run the three filters separately.

Run: `cargo test -p ryo-frontend`
Expected: the full frontend suite passes.

- [ ] **Step 5: Commit identity-keyed resolution**

```bash
git add ryo-frontend/src/sema/resolution.rs ryo-frontend/src/sema/nominal_identity_tests.rs ryo-frontend/src/sema/tests_structs.rs ryo-frontend/src/sema/tests_enums.rs ryo-frontend/src/sema/tests_errors.rs
git commit -m "refactor: resolve nominal dependencies by identity (I-284)"
```

### Task 4: Documentation, Full Verification, and Review

**Files:**
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/implementation_roadmap.md`
- Modify: `ISSUES.md`
- Delete: `docs/dev/architectural_fixes/nominal_identity_plan.md`

**Interfaces:**
- Consumes: the completed identity behavior from Tasks 1–3.
- Produces: current-pipeline documentation with no stale nominal-identity statements, an accurate remaining scope for I-284, a deleted temporary plan, and a fully verified branch.

- [ ] **Step 1: Update architecture records**

Move the implemented identity contracts into the current-pipeline sections of `pipeline_migration.md` and `guide_compiler.md`. Remove the now-completed design section and stale statements that nominal identity remains open. Read I-284 with `uv run scripts/issue.py I-284`, then edit its existing entry without changing its ID. Remove completed function, binding, backend, and nominal defects from its Summary. Retain only the unresolved compilation-owned semantic-type storage and future module-table work from its approved Resolution. Do not implement those future features in this PR. Delete this plan and remove its roadmap pointer.

- [ ] **Step 2: Run the standard verification gates**

Run each command and require a zero exit status:

```bash
cargo test --workspace
RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --check
./scripts/check_file_length.sh
git diff --check
```

Run focused JIT and AOT execution for programs using structs, enums, error families, inferred errors, and `Utf8Error`. Compare optimized and unoptimized output. Run `cargo bench -p ryo-frontend --bench frontend` and inspect tiny, nominal-heavy, and large-input cases for fixed-cost or scaling regressions. Record any deliberate performance decision with measurements.

- [ ] **Step 3: Run the required local review**

Stage new source files, then run:

```bash
coderabbit review --agent --fresh
```

Check every finding against current code. Fix valid in-scope findings with regression tests and rerun Step 2. Record brief reasons for stale or out-of-scope findings.

- [ ] **Step 4: Commit documentation and completion records**

```bash
git add docs/dev/architectural_fixes/pipeline_migration.md docs/dev/guide_compiler.md docs/dev/implementation_roadmap.md ISSUES.md docs/dev/architectural_fixes/nominal_identity_plan.md
git commit -m "dev: record nominal declaration identity (I-284)"
git status --short --branch --untracked-files=all
```

Expected: the worktree is clean. Leave the branch local until the user approves pushing.

## References

- Design: [Compiler Pipeline and Flow IR Migration](pipeline_migration.md)
- Spec: [Section 3](../../specification.md) (types), [Section 6](../../specification.md#6-functions--closures) (functions), and [Section 7](../../specification.md) (errors).
- Dev: [Compiler guide](../guide_compiler.md)
- Milestones and delivery: [Implementation roadmap](../implementation_roadmap.md)
