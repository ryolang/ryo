# Compilation-Owned Semantic Type Storage Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `CompilationContext` own the pool used by executable parsing, semantic analysis, Flow, ownership, and backend emission.

**Architecture:** Add the existing combined `InternPool` to `CompilationContext`, then expose scoped source/pool and pool/declaration-only borrows for phases that need disjoint access. High-level Sema and backend-transition APIs accept only the context; low-level IR and raw-codegen APIs retain standalone pools for synthetic tests.

**Tech Stack:** Rust, existing `InternPool`, `SourceDb`, `DeclarationTable`, Sema, Flow, Cargo workspace tests.

**Spec:** `docs/superpowers/specs/2026-12-16-compilation-type-context-design.md`

## Global Constraints

- Preserve language syntax, semantics, diagnostics, ownership behavior, and JIT/AOT output.
- No detached-pool state, pool swap, raw-pointer/self-referential context, or `Rc<RefCell<_>>` escape hatch.
- Keep `TypeId` pool-local and retain existing artifact provenance and nominal-current checks.
- Keep standalone pools in low-level lexer/IR/type tests and mechanical raw-codegen APIs.
- Do not split string/type storage, implement I-299 input partitioning, or start I-303 performance work.
- Follow existing module responsibilities, test conventions, and the workspace lint/file-length gates.

## Review Focus

- Repeated source revisions in one context: retain historical types but reject stale executables; covered by Tasks 2 and 3.
- Foreign sources, pools, and artifacts: fail validation without semantic mutation; covered by Tasks 1 and 3.
- Failed registration or nominal resolution: roll back declarations and prevent executable publication; covered by Tasks 1 and 2.
- Attempts to replace a source or mutate the pool while `BackendReady` is live: rejected by Rust; covered by Task 3's compile-fail tests.
- Standalone synthetic/raw artifacts: continue to work at their low-level boundary without acquiring high-level publication guarantees; covered by Tasks 2 and 3.

---

### Task 1: Compilation-Owned Pool and Scoped Borrows

**Files:**
- Modify: `ryo-core/src/compilation.rs`
- Create: `ryo-core/src/compilation/tests.rs`
- Modify: `ryo-core/src/declaration.rs` tests
- Modify: `ryo-core/src/declaration/registration_tests.rs`

**Interfaces:**
- Consumes: existing `InternPool::new`, `SourceDb`, `DeclarationTable`, and UIR producer stamps.
- Produces:
  - `CompilationContext::{pool, pool_mut}`
  - `CompilationContext::source_and_pool_mut`
  - `CompilationContext::semantic_parts`
  - `DeclarationContext::{sources, declarations, register_declarations, register_utf8_error}` used by Task 2.

- [ ] **Step 1: Write failing context lifecycle tests**

Add `#[cfg(test)] mod tests;` and tests named:

- `context_retains_pool_across_source_revisions`: intern a string, capture `pool().identity()` and its `StringId`, replace a registered source, and assert the same identity resolves identical text afterward.
- `source_and_pool_mut_rejects_a_foreign_source_without_mutation`: capture `string_count()`, request another context's `SourceId`, assert `SourceError::WrongContext`, and assert the count is unchanged.
- `semantic_split_registers_against_the_owned_pool`: construct a source-backed UIR through `pool_mut`, call `semantic_parts`, register through the declaration view, and assert the returned ID resolves through `declarations()`.

- [ ] **Step 2: Run the tests and verify the new API is absent**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-core compilation::tests -- --nocapture`

Expected: FAIL to compile because the pool accessors and scoped phase APIs do not exist.

- [ ] **Step 3: Add pool ownership and declaration-only views**

In `compilation.rs`, add a private `pool: InternPool`, initialized in `new()`, plus:

```rust
pub fn pool(&self) -> &InternPool;
pub fn pool_mut(&mut self) -> &mut InternPool;
pub fn source_and_pool_mut(
    &mut self,
    source: SourceId,
) -> Result<(&Source, &mut InternPool), SourceError>;
pub fn semantic_parts(&mut self) -> (&mut InternPool, DeclarationContext<'_>);
```

Add `DeclarationContext<'a>` in `compilation.rs` with shared `&SourceDb`, exclusive `&mut DeclarationTable`, read-only accessors, and validated registration methods. Factor declaration registration into one private helper used by both the context and its view so source validation and atomic commit have one implementation.

Change the high-level registration signatures to:

```rust
impl CompilationContext {
    pub fn register_declarations(
        &mut self,
        uir: &Uir,
    ) -> Result<DeclarationRegistration, DeclarationError>;
    pub fn register_utf8_error(&mut self) -> Result<DeclId, DeclarationError>;
}

impl DeclarationContext<'_> {
    pub fn register_declarations(
        &mut self,
        uir: &Uir,
        pool: &InternPool,
    ) -> Result<DeclarationRegistration, DeclarationError>;
    pub fn register_utf8_error(&mut self) -> Result<DeclId, DeclarationError>;
}
```

Do not expose a mutable declaration table or pool-replacement operation.

- [ ] **Step 4: Migrate core registration callers and prove rollback still holds**

Build registration-test UIRs with the owning context's `pool_mut`. Preserve all existing conflict, invalid-name, source-less replay, nominal-link, and rollback assertions. Add one assertion to `semantic_split_registers_against_the_owned_pool` that a metadata conflict consumes no additional declaration on replay.

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-core`

Expected: PASS, including existing registration rollback and wrong-context tests.

- [ ] **Step 5: Commit**

```bash
git add ryo-core/src/compilation.rs ryo-core/src/compilation/tests.rs ryo-core/src/declaration.rs ryo-core/src/declaration/registration_tests.rs
git commit -m "refactor: attach intern pools to compilation contexts"
```

### Task 2: Context-Only Sema and Driver Migration

**Files:**
- Modify: `ryo-frontend/src/sema/mod.rs`
- Modify: `ryo-frontend/src/sema/resolution.rs`
- Modify: `ryo-frontend/src/sema/tests.rs` and Sema test modules that construct `Sema` or retain returned pools
- Modify: `ryo-frontend/src/ownership/tests/common.rs` and ownership test callers of its full-source helpers
- Modify: `ryo-frontend/benches/frontend.rs`
- Modify: `ryo-driver/src/pipeline/mod.rs`, `run.rs`, `build.rs`, `inspect.rs`

**Interfaces:**
- Consumes: Task 1's `source_and_pool_mut`, `semantic_parts`, `DeclarationContext`, and pool accessors.
- Produces: high-level Sema functions accepting `&mut CompilationContext` without `&mut InternPool`; driver helpers and test helpers retaining the context.

- [ ] **Step 1: Add a failing same-context revision test**

In `ryo-frontend/src/sema/resolution/identity_tests.rs`, add `source_revisions_share_only_the_context_owned_pool`:

1. Register `struct Box:\n\tvalue: int\nfn main():\n\treturn\n` and lower/analyze it through the context.
2. Save the pool identity, `Box` declaration ID, and current nominal `TypeId`.
3. Replace the source with `value: str`, lower/analyze through the same context, and assert identical pool identity, different declaration and type IDs, and retained reverse lookup for the old type.

Use `source_and_pool_mut` for parsing and call `analyze_buffered_report(&uir, &mut sink, input, path, &mut context)` with no external pool. This test must coexist with the existing current/stale nominal checks rather than replacing them.

- [ ] **Step 2: Run the test and verify the old two-owner API rejects it**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend source_revisions_share_only_the_context_owned_pool -- --nocapture`

Expected: FAIL because high-level Sema still requires a separately borrowed pool and the new call signature is unavailable.

- [ ] **Step 3: Make Sema's public entry points context-only**

Use these signatures, preserving argument order otherwise:

```rust
pub fn analyze(
    uir: &Uir,
    sink: &mut DiagSink,
    source: &str,
    file_path: &Path,
    context: &mut CompilationContext,
) -> Vec<Tir>;

pub fn analyze_buffered(
    uir: &Uir,
    sink: &mut DiagSink,
    source: &str,
    file_path: &Path,
    context: &mut CompilationContext,
) -> (Vec<Tir>, Vec<Diag>);

pub fn analyze_buffered_report(
    uir: &Uir,
    sink: &mut DiagSink,
    source: &str,
    file_path: &Path,
    context: &mut CompilationContext,
) -> SemaReport;
```

At the start of `Sema::run`, call `context.semantic_parts()`. Keep `Sema.pool: &mut InternPool`, but change `Sema.context` to the declaration-only view. Keep the existing private `Sema::new` usable by resolver tests by accepting the split pool and view. Registration and `Utf8Error` calls use those view methods.

Do not change `DeclState`, nominal resolver states, scheduling, failure recovery, or diagnostics.

- [ ] **Step 4: Migrate drivers and frontend helpers to the owned pool**

- Driver parsing uses `source_and_pool_mut`; scope that borrow so later `&mut CompilationContext` Sema calls are valid.
- Remove the pool parameter from `lower_and_analyze`; use `context.pool()` for Flow/ownership and display operations.
- Sema test `lower` helpers return `(Uir, CompilationContext, DiagSink)` or the existing diagnostic container, not an owned independent pool.
- Change `RunOk` to `(Vec<Tir>, CompilationContext)` and make `run_with_errors*` retain the context in its existing result position. Tests borrow `context.pool()` for inspection.
- Full-source ownership helpers return `CompilationContext` in place of `InternPool`; raw ownership fixtures that never invoke Sema remain unchanged.
- Bench parse/Sema helpers return the AST/TIRs with `CompilationContext`, not a separate pool.
- Direct resolver tests call `semantic_parts` before `Sema::new` and keep both halves for the test's duration.

Run: `CARGO_INCREMENTAL=0 cargo check --workspace --all-targets`

Expected: PASS with no independent-pool calls left in high-level Sema or driver paths.

- [ ] **Step 5: Run frontend, driver, and revision tests**

Run:

```bash
CARGO_INCREMENTAL=0 cargo test -p ryo-frontend source_revisions_share_only_the_context_owned_pool -- --nocapture
CARGO_INCREMENTAL=0 cargo test -p ryo-frontend
CARGO_INCREMENTAL=0 cargo test -p ryo-driver
```

Expected: PASS. The new revision test proves one owned pool and retained nominal history; existing tests prove diagnostics, recovery, cleanup, and source behavior are unchanged.

- [ ] **Step 6: Commit**

```bash
git add ryo-frontend ryo-driver
git commit -m "refactor: analyze through compilation-owned pools"
```

### Task 3: BackendReady Borrows the Context Pool

**Files:**
- Modify: `ryo-frontend/src/pipeline.rs`
- Modify: `ryo-frontend/src/pipeline/validation/tests.rs` and declaration/nominal transition tests
- Modify: `ryo-driver/src/pipeline/run.rs`, `build.rs`, `inspect.rs`
- Modify: `ryo-backend` tests only where they exercise the high-level transition

**Interfaces:**
- Consumes: Task 2's context-only driver/Sema path and existing representation validation.
- Produces: `CleanupProgram::require_backend_transition(&CompilationContext)` and `BackendReady::pool()` derived from that context.

- [ ] **Step 1: Write failing publication and compile-fail tests**

Update the `BackendReady` compile-fail example to accept only `&mut CompilationContext`, obtain a ready handle, then attempt both `replace_source` and `pool_mut().intern_str("blocked")` before using the handle. Keep these as separate functions so each borrow violation is diagnosed.

Add/adjust runtime tests named:

- `backend_transition_uses_the_context_pool_for_current_rebuilt_artifacts`: analyze two source revisions in one context; the old cleanup artifact is rejected and the rebuilt artifact succeeds through the same context.
- `backend_transition_rejects_artifacts_from_a_foreign_pool`: produce artifacts with another context, then require rejection by the supplied context before decoding names or types.

Preserve explicit wrong-pool checks at the low-level `BuiltProgram`/representation-validation boundary rather than deleting their coverage.

- [ ] **Step 2: Run the focused tests and verify the API is not yet context-only**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend backend_transition_ -- --nocapture`

Expected: FAIL because `require_backend_transition` still requires a separate pool and the new tests cannot compile.

- [ ] **Step 3: Derive BackendReady's pool from its context**

Use:

```rust
pub fn require_backend_transition<'a>(
    &'a self,
    context: &'a CompilationContext,
) -> Result<BackendReady<'a>, String>;
```

At the start, set `let pool = context.pool()` and run every existing source, declaration, type, Flow, cleanup, call, and ABI validation against that pool. Store the shared context in `BackendReady`; implement `pool()` as `self.context.pool()`. Do not add a pool setter or relax raw-codegen mechanical APIs.

Migrate driver display/drop logic to use `backend.pool()` or `context.pool()` with shared borrows. Do not hold a mutable pool borrow across analysis or backend publication.

- [ ] **Step 4: Verify publication, compile-fail borrows, and driver execution**

Run:

```bash
CARGO_INCREMENTAL=0 cargo test -p ryo-frontend backend_transition_ -- --nocapture
CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --doc
CARGO_INCREMENTAL=0 cargo test -p ryo-driver
CARGO_INCREMENTAL=0 cargo test -p ryo-backend
```

Expected: PASS, including the compile-fail source-replacement and pool-mutation examples.

- [ ] **Step 5: Commit**

```bash
git add ryo-frontend ryo-driver ryo-backend
git commit -m "refactor: retain context-owned pools through emission"
```

### Task 4: Close the Identity Boundary and Verify the PR

**Files:**
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`
- Modify: `docs/dev/guide_compiler.md`
- Modify: `ISSUES.md` via `scripts/issue.py`
- Delete after implementation is green: `docs/superpowers/specs/2026-12-16-compilation-type-context-design.md` and this plan
- Modify only stale I-284 references found in affected source/docs

**Interfaces:**
- Consumes: all previous tasks' validated ownership and publication contracts.
- Produces: current architecture documentation and I-299's explicit module/input follow-up boundary.

- [ ] **Step 1: Update documentation and close I-284**

Document the context-owned pool, scoped parsing/semantic borrows, retained nominal history, and `BackendReady` shared context borrow. State that I-299 owns module tables, per-declaration inputs, immutable `DeclId`-keyed artifacts, and read-mostly body analysis.

Run: `uv run scripts/issue.py delete I-284 --yes`

Search remaining non-scratch `I-284` references and replace now-dangling issue pointers with self-contained descriptions. Remove this temporary design and plan only after Tasks 1–3 are green; retain `pipeline_migration.md` for the remaining architecture program.

- [ ] **Step 2: Exercise real JIT and AOT paths and run all standard checks**

Run:

```bash
cargo run -- run examples/hello_world.ryo
cargo run -- build examples/hello_world.ryo
./examples/hello_world
cargo fmt
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --check
./scripts/check_file_length.sh
```

Expected: hello-world JIT and AOT output match; every workspace test, lint, format, and file-length check passes. Remove the generated `examples/hello_world` binary and inspect `git status` for other generated files.

- [ ] **Step 3: Run the required review and address only verified in-scope findings**

Stage all new source files, then run `coderabbit review --agent --fresh` from the branch worktree. Check each finding against current code, add regression coverage for valid issues, and rerun affected tests plus the standard checks after fixes. Do not pull I-303 performance work into this PR.

- [ ] **Step 4: Commit and inspect the final branch**

```bash
git add -A
git commit -m "docs: record compilation-owned semantic types"
git status --short
git diff --check origin/main...HEAD
```

Expected: no unintended tracked or generated files. Report the PR as ready for the user's push/merge decision, with any unrun Linux ASan/Valgrind check stated explicitly rather than inferred.
