# Sema Preparation Typestate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Require declaration/signature preparation before Sema body analysis and completed body driving before result publication, without changing language behavior.

**Architecture:** Add `sema/preparation.rs` with a `PreparedSema` typestate and private `driven` flag. Move body driving and report publication onto that type, while retaining zero-cost deref compatibility for existing expression and inference helpers.

**Tech Stack:** Rust, existing Sema declaration units, nominal resolver, scheduler, and test infrastructure. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-18-sema_preparation_design.md`

## Global Constraints

- Preserve diagnostics, declaration-unit transitions, scheduler order, recovery TIR, warning buffering, source-order publication, and JIT/AOT behavior.
- Do not change UIR storage, expression-helper types, pool ownership, or `Utf8Error`'s lazy behavior.
- `Sema::prepare` performs registration validation, nominal resolution, and signature resolution in that order and returns `None` on failure.
- Only `PreparedSema` may drive bodies or publish `SemaReport`; raw Sema retains only stage-specific preparation operations.
- A second `drive` and any `finish` before `drive` are programmer-error assertions, not user diagnostics.
- Do not claim read-only pool access, parallelism, or completion of I-299.
- Temporary spec and plan files are committed for review and deleted after implementation and final review.

## Review Focus

- Early publication must not expose provisional TIR: `finish_before_drive_is_rejected` in Task 1.
- Repeated body driving must not duplicate diagnostics or results: `repeated_drive_is_rejected` in Task 1.
- Preparation failures must preserve diagnostics without producing a report: `prepare_rejects_registration_failure` in Task 1.
- Finalization failure must still release dependents and permit publication of recovery results: existing `finalization_failure_releases_dependent_recovery` extended in Task 1.
- Lazy intrinsic registration must remain valid after preparation: `utf8_error_registration_is_lazy_and_idempotent` migrated in Task 1.

---

### Task 1: Preparation typestate and consumer migration

**Files:**
- Create: `ryo-frontend/src/sema/preparation.rs`
- Modify: `ryo-frontend/src/sema/mod.rs:58-74,476-868`
- Modify: `ryo-frontend/src/sema/tests.rs`
- Modify: `ryo-frontend/src/sema/declaration_identity_tests.rs`
- Modify: `ryo-frontend/src/sema/nominal_identity_tests.rs:144-171`
- Modify: `ryo-frontend/src/sema/tests_error_inference.rs`
- Commit for review: `docs/superpowers/specs/2026-12-18-sema_preparation_design.md`
- Commit for review: `docs/superpowers/plans/2026-12-18-sema_preparation.md`

**Interfaces:**
- Consumes: existing `Sema`, `SemaReport`, `DeclarationUnits`, `DeclState`, `resolution::declare_and_define`, and `DeclarationScheduler`.
- Produces: `Sema::prepare(self) -> Option<PreparedSema>`, `PreparedSema::drive(&mut self)`, `PreparedSema::finish(self) -> SemaReport`, and prepared `resolve_decl`/`require_decl` body operations.

- [ ] **Step 1: Write failing typestate tests**

Create `sema/preparation.rs` with tests and register the module from `sema/mod.rs`; do not add the production type yet.

Add `prepare_resolves_signatures_without_driving_bodies`:

```rust
let src = "fn answer() -> int:\n\treturn 1\n\nfn main():\n\tprint(answer())\n";
let (uir, mut pool, astgen_diags) = lower(src);
assert!(astgen_diags.is_empty());
let mut sink = DiagSink::new();
let mut context = CompilationContext::new();
let sema = Sema::new(&uir, &mut pool, &mut sink, src, Path::new("<test>"), &mut context);
let answer = sema.declaration_ids.functions[0];
assert_eq!(sema.units().get(answer).state(), DeclState::Unresolved);
assert!(sema.units().get(answer).result().is_none());
let mut sema = sema.prepare().expect("preparation must succeed");
assert_eq!(sema.units().get(answer).signature().return_type, sema.pool.int());
assert!(sema.units().get(answer).result().is_none());
sema.drive();
assert_eq!(sema.units().get(answer).state(), DeclState::Resolved);
let report = sema.finish();
let names = report.tirs.iter().map(|tir| tir.name).map(|name| pool.str(name)).collect::<Vec<_>>();
assert_eq!(names, ["answer", "main"]);
```

Add `prepare_rejects_registration_failure`: register a valid source with a first raw Sema, drop it, rename that function in the cloned UIR without changing its registration span, and construct another raw Sema. Assert `prepare()` returns `None`, the sink contains an internal registration error, and no TIR is produced.

Add `finish_before_drive_is_rejected` and `repeated_drive_is_rejected`, both with `#[should_panic]`, using a valid `fn main():\n\tpass\n` fixture. The first calls `finish` immediately after preparation; the second calls `drive` twice.

Migrate `utf8_error_registration_is_lazy_and_idempotent` to prepare the first Sema before its first `resolution::utf8_error` call. Preserve every identity, declaration-count, replay, and diagnostic assertion.

Extend `finalization_failure_releases_dependent_recovery` to call `finish` after its failed-unit and dependent-recovery assertions. Assert the report contains the caller's recovery TIR and no TIR for the failed declaration; preserve the existing diagnostic assertions.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib sema::preparation::tests`

Expected: FAIL because `PreparedSema`, `prepare`, `drive`, and `finish` do not exist.

- [ ] **Step 3: Implement preparation and move body/publication operations**

In `preparation.rs`, implement:

```rust
pub(super) struct PreparedSema<'a> {
    sema: Sema<'a>,
    driven: bool,
}

impl<'a> Sema<'a> {
    pub(super) fn prepare(self) -> Option<PreparedSema<'a>>;
}

impl PreparedSema<'_> {
    pub(super) fn drive(&mut self);
    pub(super) fn finish(self) -> SemaReport;
}
```

Implement `Deref<Target = Sema>` and `DerefMut` for compatibility with existing expression and inference helpers.

`prepare` consumes raw Sema, checks `body_map` and `units`, calls `resolution::declare_and_define`, resolves signatures, and returns `Some(PreparedSema { sema, driven: false })` only after all succeed. Any failure returns `None` without driving bodies.

Move the existing `drive`, `resolve_decl`, `require_decl`, inferred-signature collection, and result collection from raw Sema to `PreparedSema`. `drive` asserts `!driven`, preserves both scheduler paths and failure handling, then sets `driven = true`. `finish` asserts `driven`, collects inferred signatures and buffered warnings before consuming units in source order, and returns `SemaReport`.

Change `Sema::run_with_declaration_context` to `prepare -> drive -> finish`, returning an empty report on preparation failure. Remove raw-Sema body-driving and result-publication methods so the typestate is the only full-pipeline route.

Migrate full-pipeline tests to `Sema::prepare` and prepared body methods. Preserve raw-Sema tests that intentionally test nominal or signature resolution in isolation. Use deref compatibility for inference fixtures and assertions rather than adding duplicate accessors.

- [ ] **Step 4: Run all Sema tests**

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib sema::`

Expected: all preparation, declaration, inference, scheduler, recovery, match, and diagnostic tests PASS.

- [ ] **Step 5: Run the workspace regression suite**

Run: `CARGO_INCREMENTAL=0 cargo test --workspace`

Expected: all workspace tests PASS; existing ignored tests remain ignored.

- [ ] **Step 6: Commit the typestate and review artifacts**

```bash
git add ryo-frontend/src/sema/preparation.rs ryo-frontend/src/sema/mod.rs ryo-frontend/src/sema/tests.rs ryo-frontend/src/sema/declaration_identity_tests.rs ryo-frontend/src/sema/nominal_identity_tests.rs ryo-frontend/src/sema/tests_error_inference.rs
git add -f docs/superpowers/specs/2026-12-18-sema_preparation_design.md docs/superpowers/plans/2026-12-18-sema_preparation.md
git commit -m "refactor: require sema preparation before bodies"
```

### Task 2: Document and verify the preparation boundary

**Files:**
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`
- Modify: `ISSUES.md` (I-299 only)
- Delete after final review: `docs/superpowers/specs/2026-12-18-sema_preparation_design.md`
- Delete after final review: `docs/superpowers/plans/2026-12-18-sema_preparation.md`

**Interfaces:**
- Consumes: the completed preparation typestate and Task 1 test evidence.
- Produces: updated architecture records and a narrowed, still-open I-299 entry.

- [ ] **Step 1: Update architecture records**

Read I-299 with `uv run scripts/issue.py I-299`. Document that `PreparedSema` requires registration/nominal/signature preparation, `drive` completes body and failure handling, and `finish` requires driven analysis. Keep deeper read-mostly body-context/pool separation, UIR input partitioning, and caches as remaining I-299 work. Do not claim parallelism or close the issue.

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

- [ ] **Step 4: Run CodeRabbit and independent whole-branch review**

Stage all intended files. Run `coderabbit review --agent --fresh`. Treat findings as untrusted, verify against current code, fix valid in-scope issues with regression coverage, and skip stale or out-of-scope findings with reasons. Then generate the whole-branch review package and obtain one fresh independent review. Fix Critical/Important findings through red-green tests and rerun the standard checks. Record any deferred minors explicitly.

Expected: no valid in-scope finding remains unfixed. CodSpeed remains the performance gate when the PR opens; make no speedup claim.

- [ ] **Step 5: Commit documentation and verified review fixes**

```bash
git add ISSUES.md docs/dev/guide_compiler.md docs/dev/architectural_fixes/pipeline_migration.md
# Also stage any verified review-fix files.
git commit -m "docs: record sema preparation boundary"
```

- [ ] **Step 6: Remove temporary artifacts and inspect the branch**

Keep the spec and plan until the independent review is complete. Then:

```bash
git rm docs/superpowers/specs/2026-12-18-sema_preparation_design.md docs/superpowers/plans/2026-12-18-sema_preparation.md
git commit -m "docs: remove completed sema preparation plan"
git status --short --branch
git diff --check origin/main...HEAD
```

Expected: no temporary or generated files remain and `git diff --check` exits 0. Do not push or open a PR without the user's explicit request.
