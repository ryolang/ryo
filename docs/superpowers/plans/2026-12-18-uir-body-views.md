# Borrowed UIR Body Views Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restrict Sema body analysis to one checked borrowed UIR body and resolved declaration contracts, with no whole-UIR escape.

**Architecture:** Add identity-bound `UirBody` and restricted `UirTypeExprView` readers in core. Move whole-program UIR into raw preparation and `PreparedSema`; keep the existing body-helper `Sema` shape but remove its program instruction/body storage. Store call contracts and recovered call-argument facts at declaration/body level.

**Tech Stack:** Rust, existing `ryo-core` UIR arenas and artifact identities, existing Sema preparation/declaration state machines, Cargo tests.

**Spec:** `docs/superpowers/specs/2026-12-18-uir-body-views-design.md`

## Global Constraints

- Preserve language behavior, diagnostics, scheduling, recovery TIR, source-order publication, and JIT/AOT output.
- No public `&Uir` escape or `Deref<Target = Uir>` from `UirBody`; no duplicate wire layouts.
- No instruction copying, physical per-declaration arenas, ID remapping, pool rewrite, caching, parallelism, or performance work.
- Keep whole-UIR reads in preparation and program-level graph operations only.
- Preserve `Unresolved -> InProgress -> Resolved/Failed`, single driving, and driven-before-publication guards.
- Follow existing module responsibilities and keep every Rust file below 2000 lines.

## Review Focus

- A map/view from another UIR or body must not decode equal-numbered local handles: Task 1 provenance and foreign-instruction tests.
- Orphan and foreign references must fail before wire decoding rather than panic inside a decoder: Task 1 checked-read tests.
- Uppercase function-call recovery must mark `&` arguments only in its own body: Task 2 recovery and standalone-borrow tests.
- Inferred callers need callee names, spans, modes, and final signatures without reading callee UIR: Tasks 2 and 4 contract tests plus the full inference suite.
- Invalid lifecycle transitions and interrupted/failed publication must retain existing guards: Task 4 preparation tests and Task 5 release/JIT/AOT verification.
- Membership checks sit on hot decoder paths: Task 5 CodSpeed review; do not remove validation to hide a regression.

---

### Task 1: Core body and type-expression views

**Files:**
- Modify: `ryo-core/src/uir.rs`
- Modify: `ryo-core/src/uir/body_map.rs`
- Modify: `ryo-core/src/uir/views.rs`
- Modify: `ryo-core/src/uir/match_.rs`
- Modify: `ryo-core/src/uir/destructure.rs`
- Test: `ryo-core/src/uir/body_map.rs` test module

**Interfaces:**
- Produces: `UirBodyMap::body<'a>(&'a self, uir: &'a Uir, body: usize) -> Result<UirBody<'a>, BodyViewError>`.
- Produces: `BodyViewError::{WrongUir, InvalidBody { body: usize } }` with `Display` and `Error`.
- Produces: `UirBody::{index, metadata, instructions, statements, get, inst, span, slot, is_direct_catch_match}`; `get` returns `Option<&Inst>`, `slot` returns the checked `BodySlot`, and convenience reads panic only on an internal invariant violation.
- Produces: same-named `UirBody` decoder delegates for every existing `Uir` instruction view (`call`, `method_call`, declarations/assignments, loops, literals, `error_construct`, `if`, `match`, `catch`, and `destructure`), with unchanged return types.
- Produces: `Uir::type_expr_view(&self) -> UirTypeExprView<'_>` and `UirTypeExprView::{len, type_expr, type_expr_list, type_field_list}`; `len` returns the node-arena length and the other methods have the same return types as their `Uir` counterparts.
- Consumes: existing `Uir::identity()`, `UirBodyMap::slot()`, dense body instruction lists, and wire decoders.

- [ ] **Step 1: Write failing provenance and equivalence tests**

Add `body_views_preserve_membership_and_decoding`, `body_view_rejects_wrong_uir_and_body`, `body_view_rejects_foreign_and_orphan_instructions_before_decoding`, and `type_expr_view_matches_uir_storage` using the existing two-body builder pattern in `body_map.rs:823`.

Assert both views expose their exact dense lists, root statements, metadata, slots, instruction pointers, spans, direct-catch flags, and representative call/var-decl wire fields. Assert a map paired with an independently built UIR returns `WrongUir`, body index `2` in a two-body fixture returns `InvalidBody { body: 2 }`, and another body's statement plus an unreferenced instruction return `None` from `get`. Use `catch_unwind` to assert a foreign statement passed to `var_decl_view` is rejected by membership validation. Compare every type-expression node and child list against whole-UIR reads.

Retain the existing reserved-zero wire test; `InstRef` itself is non-zero, so zero rejection remains a body-map validation responsibility.

- [ ] **Step 2: Run the core tests and confirm the new APIs are missing**

Run: `cargo test -p ryo-core --lib uir::body_map::tests`
Expected: compilation failure because `UirBody`, `BodyViewError`, `body`, and `type_expr_view` do not exist.

- [ ] **Step 3: Implement identity-bound views and shared decoder delegates**

Store the originating `ArtifactId` in `UirBodyMap` during `compute_body_map`. Construct `UirBody` only after identity and body-index checks. Keep its `&Uir` private, with at most a `pub(crate)` core accessor for decoder implementations; membership-check every instruction/span/decoder read through `map.slot(inst).body == view.index()` before using existing arenas.

Implement view delegates in the modules that own the original decoders. Do not expose whole UIR publicly or duplicate payload layout logic. Add `UirTypeExprView` over only the three type-expression arenas.

- [ ] **Step 4: Run all core tests**

Run: `cargo test -p ryo-core --lib`
Expected: all existing and new tests pass, including reserved-zero, cross-body, malformed-wire, and type-cycle validation.

- [ ] **Step 5: Commit**

```bash
git add ryo-core/src/uir.rs ryo-core/src/uir/body_map.rs ryo-core/src/uir/views.rs ryo-core/src/uir/match_.rs ryo-core/src/uir/destructure.rs
git commit -m "refactor: add checked UIR body views"
```

### Task 2: Prepared call contracts and body-local borrow metadata

**Files:**
- Modify: `ryo-frontend/src/sema/mod.rs`
- Modify: `ryo-frontend/src/sema/preparation.rs`
- Modify: `ryo-frontend/src/sema/declaration.rs`
- Modify: `ryo-frontend/src/sema/call.rs`
- Modify: `ryo-frontend/src/sema/expr/candidates.rs`
- Modify: `ryo-frontend/src/sema/expr/mod.rs`
- Modify: `ryo-frontend/src/sema/expr/walker/variant_tasks.rs`
- Modify: `ryo-frontend/src/sema/errors.rs`
- Test: `ryo-frontend/src/sema/tests_borrows.rs`
- Test: `ryo-frontend/src/sema/preparation.rs` test module

**Interfaces:**
- Consumes: Task 1 `UirBodyMap::body` and `UirBody` decoders/slots.
- Produces: `FunctionSig { params: Vec<TypeId>, param_modes: Vec<ParamMode>, return_type: TypeId }`.
- Produces: `FuncCtx<'a>::new(decl: DeclId, uir: UirBody<'a>, builder: TirBuilder) -> Self`.
- Produces: `FuncCtx::uir(&self) -> &UirBody`, `is_call_arg(&self, inst: InstRef) -> bool`, and `mark_call_arg(&mut self, inst: InstRef)`.
- Changes: `analyze_function` and `resolve_error` receive the current body context instead of reading call-argument metadata from `Sema`.

- [ ] **Step 1: Add signature regression and recovered-call characterization tests**

Add `prepare_preserves_parameter_modes` with parameters declared `inout`, `move`, and ordinary borrow; assert the prepared `FunctionSig.param_modes` equals `[Inout, Move, Borrow]` in source order.

Add `uppercase_recovered_call_keeps_borrow_arguments_body_local` to `tests_borrows.rs` using `fn Bump(inout value: int)`, an uppercase `Bump(&value)` call, and another body's standalone `x = &value`. Assert exactly one `BorrowMismatch`, located at the standalone borrow; the uppercase call must produce no borrow diagnostic. Keep `borrow_outside_call_rejected` as the independent negative case.

- [ ] **Step 2: Run focused tests and establish the baseline**

```bash
cargo test -p ryo-frontend --lib sema::preparation::tests::prepare_preserves_parameter_modes
cargo test -p ryo-frontend --lib sema::tests_borrows::uppercase_recovered_call_keeps_borrow_arguments_body_local
```

Expected: the signature test fails compilation because `param_modes` is absent. The recovered-call characterization passes before migration and must continue passing with body-local metadata; a new diagnostic on the uppercase call means the migration dropped its recovered arguments.

- [ ] **Step 3: Store modes and construct `FuncCtx` from a checked view**

Resolve and install parameter modes with signature types. Change direct-call checking in `call.rs` to clone/read `sema.units().get(callee).signature().param_modes`; remove its callee `uir.func_bodies` lookup.

In `PreparedSema::resolve_decl`, create the current `UirBody` before `analyze_function`. Build `FuncCtx` from that view and size all per-body tables from `view.instructions().len()`.

- [ ] **Step 4: Replace global call-argument state with a dense `FuncCtx` table**

Allocate one `Vec<bool>` per body. During `FuncCtx::new`, scan only its direct `Call` and `MethodCall` instructions and mark arguments through `BodySlot.local`; do not mark method receivers. Replace `sema.call_arg_refs[...]` reads/writes with `fcx.is_call_arg`/`mark_call_arg`, and pass `fcx` through both `resolve_error` call sites. Remove `Sema.call_arg_refs` and the program-wide collector.

- [ ] **Step 5: Run Sema borrow, call, and inference tests**

Run: `cargo test -p ryo-frontend --lib sema::`
Expected: all Sema tests pass; uppercase and ordinary calls retain borrow behavior, and inferred callees retain their modes.

- [ ] **Step 6: Commit**

```bash
git add ryo-frontend/src/sema
git commit -m "refactor: localize Sema body call inputs"
```

### Task 3: Route all body reads through the current view

**Files:**
- Modify: `ryo-frontend/src/sema/stmt.rs`
- Modify: `ryo-frontend/src/sema/errors.rs`
- Modify: `ryo-frontend/src/sema/builtins.rs`
- Modify: `ryo-frontend/src/sema/match_.rs`, `match_/plan.rs`, and `match_/diagnostics.rs`
- Modify: `ryo-frontend/src/sema/expr/mod.rs`, `operators.rs`, `variants.rs`, `candidates.rs`, `methods.rs`
- Modify: `ryo-frontend/src/sema/expr/walker.rs` and `walker/{match_tasks,struct_tasks,variant_tasks}.rs`
- Modify: `ryo-frontend/src/sema/call.rs`
- Modify: `ryo-frontend/src/sema/mod.rs`

**Interfaces:**
- Consumes: `FuncCtx::uir`, `FuncCtx::is_call_arg`, and Task 1 view decoders.
- Produces: `FuncCtx::{map_slot,get,set,clear}` using only the stored view; no `UirBodyMap` parameter remains.
- Changes: structural helpers such as `const_eval_int` and `unqualified_call_candidate_name` accept `&UirBody<'_>` for their instruction input.

- [ ] **Step 1: Migrate statement, call, and match reads**

Replace body-only `sema.uir` instruction/span/wire reads with `fcx.uir()` and remove `sema.body_map()` arguments from `FuncCtx` operations. Thread `&UirBody` into helpers that do not already receive `fcx`. Leave nominal resolution and program-level graph construction unchanged.

- [ ] **Step 2: Run statement/call/match tests**

```bash
cargo test -p ryo-frontend --lib sema::tests_match
cargo test -p ryo-frontend --lib sema::tests_borrows
cargo test -p ryo-frontend --lib sema::tests_structs
```

Expected: all targeted tests pass with identical diagnostics and TIR.

- [ ] **Step 3: Migrate expression, builtin, error, and walker reads**

Use the current view for constant evaluation, candidate resolution, direct-catch metadata, and all walker task decoding. Change `unqualified_call_candidate_name(sema, node)` to `unqualified_call_candidate_name(sema, uir: &UirBody, node)` so the later graph pass can supply each checked body explicitly. Do not add a raw-UIR accessor.

- [ ] **Step 4: Audit and run the complete Sema suite**

Search body-only modules for remaining `sema.uir` and `sema.body_map()` reads. Only preparation, nominal resolution, and program-level inference/graph code may remain at this stage.

Run: `cargo test -p ryo-frontend --lib sema::`
Expected: all Sema tests pass, including nested match, destructuring, lazy `Utf8Error`, recovery, and publication tests.

- [ ] **Step 5: Commit**

```bash
git add ryo-frontend/src/sema
git commit -m "refactor: read Sema instructions through body views"
```

### Task 4: Remove whole-program UIR from body `Sema`

**Files:**
- Modify: `ryo-frontend/src/sema/mod.rs`
- Create or modify: `ryo-frontend/src/sema/preparation.rs`
- Modify: `ryo-frontend/src/sema/resolution.rs`
- Modify: `ryo-frontend/src/sema/error_inference.rs`
- Modify: `ryo-frontend/src/sema/declaration.rs`
- Modify: Sema tests that construct raw `Sema` directly

**Interfaces:**
- Consumes: Task 1 `UirTypeExprView`, Task 2 body views/signatures, Task 3 explicit body readers.
- Produces: `SemaPreparation<'a>` owning `uir: &'a Uir`, `body_map: Option<UirBodyMap>`, and body `Sema<'a>`, with `prepare(self) -> Option<PreparedSema<'a>>`.
- Changes: `PreparedSema` owns whole `&Uir` and validated `UirBodyMap`; its deref target `Sema` has neither field.
- Produces: `DeclarationUnit::{name, span}` metadata and accessors; `DeclarationUnits::new` captures these from current UIR bodies.
- Changes: program graph functions use `PreparedSema`; body/inference diagnostics use declaration-unit metadata and `UirTypeExprView`.

- [ ] **Step 1: Write failing declaration-contract and phase tests**

Add `units_retain_declaration_names_and_spans` in `declaration.rs`, asserting source-order names/spans independent of `DeclId` numeric order. Extend preparation tests to assert parameter modes and declaration metadata survive preparation before driving. Keep `finish_before_drive_is_rejected` and `repeated_drive_is_rejected` unchanged.

- [ ] **Step 2: Run focused tests and confirm failure**

```bash
cargo test -p ryo-frontend --lib sema::declaration::tests
cargo test -p ryo-frontend --lib sema::preparation::tests
```

Expected: failure because declaration metadata/accessors are absent.

- [ ] **Step 3: Split preparation storage and switch annotation reads**

Move raw construction and signature resolution behind `SemaPreparation`. Preserve its deref to body `Sema` for resolved semantic operations. Replace body `Sema.uir.type_expr*` reads with its restricted `UirTypeExprView`; nominal declaration arrays and whole-function iteration remain on the preparation owner.

Move `body_map` out of body `Sema`; `PreparedSema` creates views from its own exact UIR/map pair. Public `Sema::run` constructs `SemaPreparation`, drives it, and finishes with the same empty-report failure behavior.

- [ ] **Step 4: Make declaration contracts supply cross-body metadata**

Store each current body's `StringId` name and `Span` in its `DeclarationUnit`. Replace inferred-error name/span reads from `sema.uir.func_bodies` with unit accessors. Keep `direct_named_call_graph` on `PreparedSema`, constructing a checked `UirBody` per body for candidate classification. Preserve graph order, scheduler release, failure recovery, and final signature mutation.

Update direct raw-Sema test constructors to `SemaPreparation`; body helpers and their signatures should otherwise remain stable.

- [ ] **Step 5: Audit the type boundary and run frontend tests**

Confirm body `Sema` has no `uir`, `body_map`, or program call-argument field and `UirBody` exposes no frontend raw-UIR method. A missed body read must fail compilation rather than be reintroduced through a compatibility accessor.

Run: `CARGO_INCREMENTAL=0 cargo test -p ryo-frontend --lib`
Expected: all frontend tests pass, including all preparation, identity, inference, recovery, and diagnostic-order tests.

- [ ] **Step 6: Commit**

```bash
git add ryo-frontend/src/sema
git commit -m "refactor: separate program and body Sema inputs"
```

### Task 5: Durable documentation and delivery verification

**Files:**
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`
- Modify: `ISSUES.md`
- Delete: `docs/superpowers/specs/2026-12-18-uir-body-views-design.md`
- Delete: `docs/superpowers/plans/2026-12-18-uir-body-views.md`

**Interfaces:**
- Consumes: the completed Task 4 type and lifecycle boundaries.

- [ ] **Step 1: Update durable architecture documentation**

Document that preparation/graph construction own whole UIR, body `Sema` has restricted type-expression storage, `UirBody` is identity-bound and membership-checked, parameter modes/names/spans are declaration contracts, and recovered call-argument facts are body-local. Update I-299 without closing it: remaining work is deeper pool boundaries, any physical/module partitioning required by incremental contracts, and caches/concurrent interning. Do not claim parallelism or caching.

Remove the temporary spec and plan only after these durable updates accurately describe the code.

- [ ] **Step 2: Run standard checks and inspect generated files**

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
git diff --check
git status --short
```

Expected: every command succeeds and no test artifacts need deleting.

- [ ] **Step 3: Run focused release and end-to-end checks**

```bash
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo test --release -p ryo-frontend --lib ownership::tests::frees_reassign
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo test --release -p ryo-frontend --lib ownership::tests::dead_stores::revisit_merge_preserves_last_cleanup_generation -- --exact
cargo run --quiet -- run examples/hello.ryo
cargo run --quiet -- build examples/hello.ryo
./examples/hello
rm examples/hello
```

Expected: 6 + 1 focused tests pass and both execution modes print exactly `Hello, World!`.

- [ ] **Step 4: Review and commit**

Stage all source files, run `coderabbit review --agent --fresh`, verify each finding against current code, fix only valid in-scope issues with regression coverage, and rerun standard checks after fixes. Review CodSpeed after the PR is opened; a double-digit regression requires a fix or explicit user decision.

```bash
git add -A ISSUES.md docs/dev docs/superpowers ryo-core ryo-frontend
git commit -m "docs: record UIR body input boundaries"
git status --short
```

Expected: clean worktree, no valid unresolved review finding, and no temporary spec/plan file remaining.
