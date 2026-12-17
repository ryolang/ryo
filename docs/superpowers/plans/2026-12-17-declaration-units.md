# Declaration-keyed Sema Units Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give every function declaration one `DeclId`-keyed owner for its Sema signature, lifecycle, inference state, and TIR result without changing language behavior or UIR storage.

**Architecture:** Add a focused `sema/declaration.rs` module containing source-ordered `DeclarationUnit` values and a private `DeclId` lookup. Migrate Sema, call resolution, and error inference to narrow unit accessors and explicit lifecycle transitions; retain body-indexed scheduler graphs only at their current-UIR boundary.

**Tech Stack:** Rust, existing `ryo-core` declaration/UIR/TIR types, existing Sema scheduler and test infrastructure. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-17-declaration-units-design.md`

## Global Constraints

- Preserve diagnostics, scheduler order, warning buffering, source-order TIR output, JIT/AOT behavior, and all existing UIR/wire representations.
- Do not add parallel execution, physical UIR extraction, pool/query caching, TIR/Flow bundles, module support, or language semantics.
- Keep `DeclId` authoritative; a unit's `body: u32` is only its current-UIR locator. Convert to `usize` only for indexing.
- Keep inference storage absent unless inferred scheduling is required. Do not iterate identity maps for production output.
- Preserve registration's existing duplicate-key error. The new duplicate-`DeclId` constructor guard is defensive and tested directly.
- Keep I-299 open and defer performance optimization unless a required performance gate exposes a regression.
- Temporary spec and plan files are committed for review and deleted only after implementation and review are complete.

## Review Focus

- Repeated `DeclId` values must never alias two current bodies: `duplicate_decl_ids_are_rejected` in Task 1.
- Failure after provisional TIR emission must remove that TIR and still release dependents: existing conflict/failure tests migrated in Task 2.
- Programs without inferred unions must not allocate inference state: `non_inferred_drive_leaves_inference_uninitialized` in Task 2.
- Equal source names with distinct IDs must retain independent signatures and results: `same_named_declarations_have_independent_units` in Task 2.
- Source-order publication must not depend on declaration indices or `HashMap` order: `units_publish_results_in_source_order` in Task 1 and existing ordered Sema suites in Task 2.

---

### Task 1: Declaration-unit model and lifecycle

**Files:**
- Create: `ryo-frontend/src/sema/declaration.rs`
- Modify: `ryo-frontend/src/sema/mod.rs:58-109`
- Test: `ryo-frontend/src/sema/declaration.rs` (`#[cfg(test)]` module)
- Commit for review: `docs/superpowers/specs/2026-12-17-declaration-units-design.md`
- Commit for review: `docs/superpowers/plans/2026-12-17-declaration-units.md`

**Interfaces:**
- Consumes: existing `DeclId::synthetic`, `Tir`, `TirBuilder`, `TypeId`, and `error_inference::InferenceState`.
- Produces: `DeclState`, `FunctionSig`, `DeclarationUnit`, and `DeclarationUnits` for Task 2.

- [ ] **Step 1: Write the failing declaration-unit tests**

Create tests with these exact assertions:

```rust
#[test]
fn units_are_decl_keyed_and_source_ordered() {
    let ids = [DeclId::synthetic(7), DeclId::synthetic(3)];
    let units = DeclarationUnits::new(&ids).unwrap();
    assert_eq!(units.len(), 2);
    assert_eq!(units.get(ids[0]).body(), 0);
    assert_eq!(units.get(ids[1]).body(), 1);
    assert_eq!(units.iter().map(|unit| unit.decl()).collect::<Vec<_>>(), ids);
    assert!(units.iter().all(|unit| unit.inference().is_none()));
}

#[test]
fn duplicate_decl_ids_are_rejected() {
    let id = DeclId::synthetic(7);
    assert_eq!(DeclarationUnits::new(&[id, id]).err(), Some(1));
}
```

Add `body_success_and_failure_transitions_own_results`: install a signature, require `begin_body() == true`, store a `Tir`, require `mark_resolved()` to produce `DeclState::Resolved`, and require a second `begin_body() == false`. On another unit, store a result, call `mark_failed()`, and assert `state() == DeclState::Failed`, `result().is_none()`, and `begin_body() == false`.

Add `resolved_units_cannot_complete_twice` with `#[should_panic]`: complete one valid unit, then call `mark_resolved()` again. This proves the invalid transition is rejected rather than silently replacing or duplicating the result.

Add `units_publish_results_in_source_order`: resolve two units whose synthetic declaration indices are deliberately out of order, call `into_results()`, and assert the TIR names remain the first and second current-UIR bodies.

Use `InternPool::new()` and `TirBuilder::new(...).with_decl(decl).finish(&[])` for fixtures. Install `FunctionSig { params: vec![], return_type: pool.void() }` before starting a body.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib sema::declaration::tests`

Expected: FAIL because `DeclarationUnit` and `DeclarationUnits` do not exist.

- [ ] **Step 3: Implement the declaration-unit types and transitions**

Move `DeclState` and `FunctionSig` from `sema/mod.rs` into `sema/declaration.rs`, making them and the signature fields `pub(super)` as needed. Re-import them in `sema/mod.rs` so the legacy tables still compile during this task.

Implement exactly these narrow APIs:

```rust
impl DeclarationUnits {
    pub(super) fn new(functions: &[DeclId]) -> Result<Self, usize>;
    pub(super) fn len(&self) -> usize;
    pub(super) fn get(&self, decl: DeclId) -> &DeclarationUnit;
    pub(super) fn get_mut(&mut self, decl: DeclId) -> &mut DeclarationUnit;
    pub(super) fn at_body(&self, body: usize) -> &DeclarationUnit;
    pub(super) fn iter(&self) -> std::slice::Iter<'_, DeclarationUnit>;
    pub(super) fn iter_mut(&mut self) -> std::slice::IterMut<'_, DeclarationUnit>;
    pub(super) fn into_results(self) -> Vec<Tir>;
}

impl DeclarationUnit {
    pub(super) fn decl(&self) -> DeclId;
    pub(super) fn body(&self) -> u32;
    pub(super) fn install_signature(&mut self, signature: FunctionSig);
    pub(super) fn signature(&self) -> &FunctionSig;
    pub(super) fn signature_mut(&mut self) -> &mut FunctionSig;
    pub(super) fn state(&self) -> DeclState;
    pub(super) fn begin_body(&mut self) -> bool;
    pub(super) fn mark_failed(&mut self);
    pub(super) fn store_result(&mut self, tir: Tir);
    pub(super) fn mark_resolved(&mut self);
    pub(super) fn result(&self) -> Option<&Tir>;
    pub(super) fn result_mut(&mut self) -> &mut Tir;
    pub(super) fn initialize_inference(&mut self);
    pub(super) fn inference(&self) -> Option<&InferenceState>;
    pub(super) fn inference_mut(&mut self) -> &mut InferenceState;
}
```

Keep fields private. `new` assigns `body` from the slice position and returns the second position for a duplicate ID. `install_signature` requires an absent signature. `begin_body` requires a signature, returns false unless `Unresolved`, and otherwise sets `InProgress`. `store_result` requires `InProgress` and no previous result. `mark_resolved` requires `InProgress` and a result. `mark_failed` accepts `Unresolved`, `InProgress`, or an already-failed unit, rejects `Resolved`, sets `Failed`, and clears the result. `inference_mut` requires prior initialization. `into_results` consumes the source-ordered vector and flattens successful results.

- [ ] **Step 4: Run the declaration-unit tests**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib sema::declaration::tests`

Expected: all new tests PASS.

- [ ] **Step 5: Commit the model and review artifacts**

```bash
git add ryo-frontend/src/sema/declaration.rs ryo-frontend/src/sema/mod.rs
git add -f docs/superpowers/specs/2026-12-17-declaration-units-design.md docs/superpowers/plans/2026-12-17-declaration-units.md
git commit -m "refactor: add declaration analysis units"
```

### Task 2: Migrate Sema consumers to declaration units

**Files:**
- Modify: `ryo-frontend/src/sema/mod.rs:75-109,414-1014`
- Modify: `ryo-frontend/src/sema/declaration.rs`
- Modify: `ryo-frontend/src/sema/error_inference.rs:16-260`
- Modify: `ryo-frontend/src/sema/call.rs:70-138`
- Test: `ryo-frontend/src/sema/declaration_identity_tests.rs`
- Test: `ryo-frontend/src/sema/tests_error_inference.rs`

**Interfaces:**
- Consumes: every Task 1 `DeclarationUnits` and `DeclarationUnit` API.
- Produces: `Sema::units() -> &DeclarationUnits`, `Sema::units_mut() -> &mut DeclarationUnits`, and the existing `Sema::body_index(decl) -> usize` restricted to UIR/graph boundaries.

- [ ] **Step 1: Add failing integration regressions**

Add `same_named_declarations_have_independent_units` in `declaration_identity_tests.rs`. Build two same-named functions at distinct spans with different return annotations, construct Sema, resolve signatures, and assert:

```rust
let first = sema.declaration_ids.functions[0];
let second = sema.declaration_ids.functions[1];
assert_ne!(first, second);
assert_eq!(sema.units().get(first).body(), 0);
assert_eq!(sema.units().get(second).body(), 1);
assert_eq!(sema.units().get(first).signature().return_type, sema.pool.int());
assert_eq!(sema.units().get(second).signature().return_type, sema.pool.str_());
```

Use the test module's existing source-lowering helpers and valid Ryo syntax; choose distinct valid source spans rather than manually duplicating registration keys.

Add `non_inferred_drive_leaves_inference_uninitialized` in `tests_error_inference.rs`: construct and drive an ordinary explicit-signature program, then assert every unit still returns `None` from `inference()` and every successfully resolved unit has a result.

- [ ] **Step 2: Run the new tests to verify they fail**

```bash
CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib same_named_declarations_have_independent_units
CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib non_inferred_drive_leaves_inference_uninitialized
```

Expected: both commands FAIL because Sema has no `units` collection yet.

- [ ] **Step 3: Replace Sema's parallel tables with the unit collection**

In `Sema`, remove `decl_state`, `body_slots`, `signatures`, `results`, `inference`, and `registration_error`. Add `units: Option<DeclarationUnits>` and these helpers:

```rust
fn units(&self) -> &DeclarationUnits;
fn units_mut(&mut self) -> &mut DeclarationUnits;
```

Construction behavior:

- Source/registration failure produces `units: None`, `body_map: None`, empty declaration IDs, and the existing early return.
- Successful registration constructs units from `DeclarationIds::functions`; a defensive duplicate failure emits an internal diagnostic at the second body and produces `units: None`.
- `Sema::body_index` delegates to `units().get(decl).body() as usize` and remains only where UIR or scheduler indexing requires it.

Migration behavior:

- `resolve_signatures` installs each computed signature exactly once.
- `drive` obtains declaration IDs and states through units. Call `initialize_inference` on every unit only after discovering an inferred program.
- `resolve_decl` uses `begin_body`, `store_result`, `mark_resolved`, and `mark_failed`. Store provisional TIR before inferred finalization, clear it on failure, and preserve the active-body re-entry guard.
- `collect_results` consumes `DeclarationUnits::into_results`.
- `call.rs` obtains the callee signature through `units().get(callee)` while retaining existing parameter-mode and arity behavior.
- `error_inference.rs` reads and mutates one declaration's unit rather than indexing separate vectors. Clone dependency, member, family, and deferred lists before mutable calls, preserving current borrow boundaries and diagnostics.
- Migrate tests that wrote `decl_state` or result fields directly to valid unit transitions and fixtures. Do not add production setters merely to preserve test shortcuts.

- [ ] **Step 4: Run all Sema tests**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib sema::`

Expected: all Sema unit, identity, inference, recovery, match, and diagnostic tests PASS with no failures.

- [ ] **Step 5: Run the workspace regression suite**

Run: `CARGO_INCREMENTAL=0 cargo test --workspace`

Expected: all workspace tests PASS; existing ignored tests remain ignored.

- [ ] **Step 6: Commit the consumer migration**

```bash
git add ryo-frontend/src/sema/declaration.rs ryo-frontend/src/sema/mod.rs ryo-frontend/src/sema/error_inference.rs ryo-frontend/src/sema/call.rs ryo-frontend/src/sema/declaration_identity_tests.rs ryo-frontend/src/sema/tests_error_inference.rs
git commit -m "refactor: key sema analysis by declaration"
```

### Task 3: Document and verify the migration stage

**Files:**
- Modify: `docs/dev/guide_compiler.md:50-68`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md:112-193,816-838`
- Modify: `ISSUES.md` (I-299 only)
- Delete after review: `docs/superpowers/specs/2026-12-17-declaration-units-design.md`
- Delete after review: `docs/superpowers/plans/2026-12-17-declaration-units.md`

**Interfaces:**
- Consumes: completed declaration-unit implementation and test evidence from Tasks 1-2.
- Produces: updated architecture documentation and a narrowed, still-open I-299 entry.

- [ ] **Step 1: Update architecture records**

Read I-299 with `uv run scripts/issue.py I-299`. Update its summary/resolution and the two architecture documents to state that declaration units own signatures, lifecycle, optional inference, and TIR by `DeclId`; source order remains authoritative; registration/body-phase separation, read-mostly analysis, and the UIR input-view/physical-partition decision remain open. Do not claim parallelism or close I-299.

- [ ] **Step 2: Run static and workspace checks**

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
git diff --check
```

Expected: every command exits 0 with no warnings, failures, over-length files, or whitespace errors.

- [ ] **Step 3: Run release and real execution checks**

```bash
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo test --release -p ryo-frontend --lib ownership::tests::frees_reassign
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo test --release -p ryo-frontend --lib ownership::tests::dead_stores::revisit_merge_preserves_last_cleanup_generation -- --exact
cargo run --quiet -- run examples/hello.ryo
cargo run --quiet -- build examples/hello.ryo
./examples/hello
rm examples/hello
```

Expected: release tests PASS; JIT and AOT each print exactly `Hello, World!`; the generated binary is removed.

- [ ] **Step 4: Run the required review gate**

Stage all intended source and documentation files. Run `coderabbit review --agent --fresh` from this worktree. Treat findings as untrusted: verify each against current code, fix valid in-scope findings with regression coverage, skip stale/out-of-scope findings with a reason, and rerun the relevant standard checks after every fix.

Expected: no valid in-scope finding remains unfixed. CodSpeed remains the compile-time performance gate when the PR is opened; do not make a speedup claim.

- [ ] **Step 5: Commit documentation and any review fixes**

```bash
git add ISSUES.md docs/dev/guide_compiler.md docs/dev/architectural_fixes/pipeline_migration.md
# Also stage any verified review-fix files.
git commit -m "docs: record declaration analysis units"
```

- [ ] **Step 6: Remove temporary artifacts and inspect the final branch**

```bash
git rm docs/superpowers/specs/2026-12-17-declaration-units-design.md docs/superpowers/plans/2026-12-17-declaration-units.md
git commit -m "docs: remove completed declaration unit plan"
git status --short --branch
git diff --check origin/main...HEAD
```

Expected: the temporary files are deleted, `git diff --check` exits 0, and the worktree has no unintended generated or scratch files. Do not push or open a PR without the user's explicit request.
