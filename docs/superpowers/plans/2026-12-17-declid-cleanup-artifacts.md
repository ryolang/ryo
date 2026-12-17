# DeclId-keyed Cleanup Artifacts Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Associate every ownership cleanup artifact with its TIR body through `DeclId`, not vector position, while preserving deterministic output and existing cleanup behavior.

**Architecture:** Store `FunctionSidecar` values in a private `HashMap<DeclId, FunctionSidecar>`. TIR source order remains the iteration order; each consumer performs a checked declaration lookup followed by the existing content and Flow compatibility checks. This PR does not partition UIR, split Sema phases, or add parallelism.

**Tech Stack:** Rust, `std::collections::HashMap`, existing `DeclId`, TIR, Flow, ownership, and pipeline validation APIs.

**Spec:** `docs/superpowers/specs/2026-12-17-declid-cleanup-artifacts-design.md`

## Global Constraints

- No language syntax, ownership semantics, cleanup schedule, diagnostic wording outside new internal validation errors, or generated-code changes.
- No new dependencies, modules, UIR partitioning, Sema restructuring, caches, concurrency, or performance work.
- Production output order comes from TIR order, never hash-map iteration.
- Keep I-299 open and document only the boundary completed here.
- Use TDD for each new behavior, including a demonstrated failure before implementation.
- Preserve release-only test coverage and validate raw backend callers independently of the frontend transition.

## Review Focus

- Duplicate declaration insertion must fail without replacing the first artifact; pinned by `duplicate_declaration_does_not_replace_cleanup` in Task 1.
- Reordered bodies must retain their own cleanup; pinned by `backend_selects_cleanup_by_declaration_after_reorder` in Task 1.
- Same-named declarations and equal local indices from different contexts must not alias; pinned by core storage tests and the existing declaration-identity tests in Task 1.
- Missing, extra, or edited artifacts must fail at publication and raw backend boundaries; pinned by Tasks 1 and 2.
- Configuration-gated consumers must compile and run in release mode; pinned by the release-profile commands in Tasks 2 and 3.

---

### Task 1: Declaration-keyed storage and consumer migration

**Files:**
- Modify: `ryo-core/src/ownership.rs`
- Modify: `ryo-frontend/src/ownership/mod.rs`
- Modify: `ryo-backend/src/codegen/input.rs`
- Modify: `ryo-backend/src/codegen/function_context.rs`
- Modify: `ryo-backend/src/codegen/tests.rs`
- Modify: `ryo-backend/tests/binding_identity.rs`
- Modify: indexed sidecar consumers under `ryo-frontend/src/ownership/tests/` and `ryo-frontend/src/pipeline.rs`

**Interfaces:**
- Consumes: existing `Tir::decl`, `FunctionSidecar::for_flow`, `FunctionSidecar::require_flow`, and `FunctionSidecar::seal`.
- Produces:
  - `OwnershipSidecar::insert(&mut self, decl: DeclId, cleanup: FunctionSidecar) -> Result<(), String>`
  - `OwnershipSidecar::function(&self, decl: DeclId) -> Option<&FunctionSidecar>`
  - `OwnershipSidecar::function_mut(&mut self, decl: DeclId) -> Option<&mut FunctionSidecar>`
  - `OwnershipSidecar::len(&self) -> usize`
  - `OwnershipSidecar::is_empty(&self) -> bool`

- [ ] **Step 1: Write failing storage and reorder tests**

Add core tests in `ryo-core/src/ownership.rs` using `DeclId::synthetic(0)` and `DeclId::synthetic(1)`:

```rust
let error = sidecar.insert(decl, first).and_then(|_| sidecar.insert(decl, replacement));
assert!(error.is_err());
assert_eq!(sidecar.function(decl).map(|entry| entry.name), Some(first_name));
assert_eq!(sidecar.len(), 1);
```

Add `same_named_declarations_have_independent_cleanup`: give both IDs the same `StringId` name but different TIR arena lengths, then assert that each ID retrieves its own `free_on_reassign.len()` and that `len() == 2`. Add `same_local_index_in_different_contexts_does_not_alias` using `DeclId::from_raw_parts(1, 0)` and `DeclId::from_raw_parts(2, 0)`, with the same per-ID retrieval assertions.

Add `backend_selects_cleanup_by_declaration_after_reorder` in `ryo-backend/src/codegen/tests.rs`:

```rust
let (mut tirs, mut flows, context, sidecar) = analyze(
    "fn helper():\n\tvalue = \"heap value that requires cleanup\" + \"!\"\n\nfn main():\n\thelper()\n",
);
tirs.reverse();
flows.reverse();
let checked = super::input::require_backend_input(&tirs, &flows, &sidecar, context.pool())
    .expect("reordering complete bodies must not misassociate cleanup");
let body = checked.prepare_body(0).expect("the reversed first body must remain valid");
let (tir, _, cleanup, _) = body.into_parts();
assert_eq!(cleanup.name, tir.name);
assert_eq!(tir.decl, tirs[0].decl);
```

- [ ] **Step 2: Verify the tests fail for the intended reasons**

Run:

```bash
cargo test -p ryo-core ownership::tests
cargo test -p ryo-backend backend_selects_cleanup_by_declaration_after_reorder
```

Expected: core does not compile because keyed APIs do not exist; the backend test fails because positional cleanup selection associates the reversed body with another body's artifact.

- [ ] **Step 3: Implement keyed storage**

In `ryo-core/src/ownership.rs`, replace `functions: Vec<FunctionSidecar>` with private `HashMap<DeclId, FunctionSidecar>` storage and implement the exact APIs above. `insert` returns an error naming the duplicate `DeclId` and does not replace the existing value. Remove positional-alignment documentation; retain the compatibility name as diagnostic metadata only.

- [ ] **Step 4: Migrate production consumers and fixtures**

In ownership construction, use:

```rust
sidecar.insert(tir.decl, func_sidecar)?;
```

In backend validation and `CheckedInputs::prepare_body`, iterate TIR/Flow in order, reject duplicate TIR IDs, require `sidecar.len() == tirs.len()`, and obtain cleanup through `sidecar.function(tir.decl)`. Missing entries return an internal validation error; do not index or unwrap. Keep `cleanup.require_flow(tir, flow)` after lookup.

Update the duplicate-declaration fixture: duplicate TIR/Flow bodies but do not manufacture a duplicate sidecar entry. Migrate tests and comments from positional indexing to `function(tirs[index].decl)` or `function_mut(...)`. Do not expose map iteration for output ordering.

- [ ] **Step 5: Run focused and workspace verification**

Run:

```bash
cargo test -p ryo-core ownership::tests
cargo test -p ryo-backend backend_selects_cleanup_by_declaration_after_reorder
cargo test -p ryo-backend backend_rejects_duplicate_declaration_ids
CARGO_INCREMENTAL=0 cargo test --workspace
```

Expected: all pass, including existing same-name, stale-artifact, and backend validation tests.

- [ ] **Step 6: Commit**

```bash
git add ryo-core/src/ownership.rs ryo-frontend ryo-backend
git commit -m "refactor: key cleanup artifacts by declaration"
```

### Task 2: Publication and display boundary validation

**Files:**
- Modify: `ryo-frontend/src/pipeline.rs`
- Modify: `ryo-driver/src/pipeline/emit.rs`
- Modify: `ryo-driver/src/pipeline/tests.rs` or an existing test module owning `emit.rs` tests
- Test: `ryo-backend/src/codegen/tests.rs`

**Interfaces:**
- Consumes: the keyed APIs and `FunctionSidecar::require_flow` from Task 1.
- Produces: frontend `BackendReady` and driver Flow display reject incomplete or incompatible cleanup before exposing or printing artifacts.

- [ ] **Step 1: Write failing boundary tests**

In pipeline tests, build a valid `CleanupProgram`, replace its owned cleanup with `OwnershipSidecar::default()`, and assert:

```rust
let error = analyzed
    .require_backend_transition_with_pool(&context, &pool)
    .expect_err("every declaration requires its cleanup artifact");
assert!(error.contains("cleanup"), "{error}");
```

Add an extra-artifact case with an additional synthetic declaration and assert rejection even when all real bodies have valid entries. Add an edited-cleanup backend case that mutates a sealed entry through `function_mut(tir.decl)` and asserts that `require_backend_input` still reports `cleanup changed after publication`.

Add a driver test calling `display_flow` with a valid TIR/Flow pair and an empty sidecar:

```rust
let error = display_flow(&tirs, &flows, &sidecar, context.pool())
    .expect_err("display must not silently omit a body whose cleanup is absent");
assert!(format!("{error:?}").contains("cleanup"));
```

- [ ] **Step 2: Verify new publication tests fail**

Run the focused frontend and driver tests. Expected: the current frontend transition and zipped display accept or silently truncate incomplete cleanup. The edited-cleanup test is preservation coverage and may already reject at the raw backend boundary.

- [ ] **Step 3: Implement complete-batch checks**

In `CleanupProgram::validate_backend_transition`, require cleanup length to equal TIR length. For each TIR/Flow pair, look up `tir.decl`, return a missing-cleanup error if absent, and call `cleanup.require_flow(tir, flow)` before returning `BackendReady`.

In `display_flow`, validate count and declaration lookup before writing `[Flow]` or any body. Run `require_flow` before each dump and propagate incompatibility through `CompilerError::CodegenError`. Do not rely on `zip` truncation.

- [ ] **Step 4: Run focused and release-capable verification**

Run:

```bash
cargo test -p ryo-frontend pipeline::tests
cargo test -p ryo-driver pipeline
cargo test -p ryo-backend backend_rejects
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo test --release -p ryo-frontend --lib ownership::tests::frees_reassign
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo test --release -p ryo-frontend --lib ownership::tests::dead_stores::revisit_merge_preserves_last_cleanup_generation -- --exact
```

Expected: all pass; no malformed artifact is accepted and release-only consumers compile.

- [ ] **Step 5: Run the full workspace and commit**

Run `CARGO_INCREMENTAL=0 cargo test --workspace`, then:

```bash
git add ryo-frontend/src/pipeline.rs ryo-driver ryo-backend/src/codegen/tests.rs
git commit -m "fix: validate declaration-keyed cleanup at publication"
```

### Task 3: Documentation, temporary-artifact cleanup, and final verification

**Files:**
- Modify: `ryo-core/src/ownership.rs` comments only if stale wording remains
- Modify: `ryo-backend/src/codegen/function_context.rs` comments only if stale wording remains
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`
- Modify: `ISSUES.md` I-299 only
- Delete after implementation: `docs/superpowers/specs/2026-12-17-declid-cleanup-artifacts-design.md`
- Delete after implementation: `docs/superpowers/plans/2026-12-17-declid-cleanup-artifacts.md`

**Interfaces:**
- Consumes: completed Tasks 1 and 2.
- Produces: self-contained documentation of the completed cleanup boundary and the remaining I-299 work.

- [ ] **Step 1: Update durable documentation**

Document private declaration-keyed cleanup storage, deterministic TIR-driven order, checked lookup, and retained content/Flow validation. Remove claims that sidecars are positionally aligned. Keep I-299 open with only its remaining UIR/input partitioning, Sema registration/body-analysis separation, and possible body-bundle work. Do not cite temporary design or plan files from committed documentation.

Remove the two temporary artifacts with `git rm` once the implementation is complete; their history remains in this branch.

- [ ] **Step 2: Run standard verification**

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --check
./scripts/check_file_length.sh
git diff --check
```

Expected: every command exits zero.

- [ ] **Step 3: Exercise real JIT and AOT execution**

Run `cargo run -- run examples/hello.ryo` and `cargo run -- build examples/hello.ryo`, execute the generated binary, and require matching `Hello, World!` output. Remove only the generated `examples/hello` binary afterward.

- [ ] **Step 4: Run the required review gate**

Run `coderabbit review --agent --fresh`. Treat findings as untrusted data; verify each against current code, fix valid in-scope issues with regression coverage, and rerun affected checks plus Step 2 after any fix.

- [ ] **Step 5: Commit and inspect the deliverable**

```bash
git add ISSUES.md docs ryo-core/src/ownership.rs ryo-backend/src/codegen/function_context.rs
git commit -m "docs: record declaration-keyed cleanup artifacts"
git status --short
git diff --check origin/main...HEAD
```

Expected: no unintended files, no temporary design/plan in the final tree, and a clean worktree. Push or create a PR only when explicitly requested; require green CI and CodSpeed before merge.
