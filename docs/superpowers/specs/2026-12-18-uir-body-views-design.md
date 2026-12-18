# Borrowed UIR body views

## Intent

Partition semantic analysis into explicit program-level and body-level inputs. Whole-program UIR remains available during registration, nominal resolution, signature resolution, and call-graph construction. Function-body analysis receives one checked borrowed body view and shared type-expression storage, not the whole instruction arena or other function bodies.

This is an I-299 representation-boundary change. It preserves language behavior, diagnostics, scheduling, recovery TIR, result order, and JIT/AOT output. It does not implement caching or parallel execution.

## Size

Medium-sized, behavior-preserving compiler refactor. The core view is small, but migrating existing body reads touches most Sema expression, statement, call, and match modules. The work lands as one coherent PR because leaving a whole-UIR escape in body `Sema` would preserve the architecture this change is intended to remove.

## Goals

- Make the current function's UIR input explicit through a borrowed `UirBody` view.
- Bind each view to its source UIR and validated `UirBodyMap`.
- Make whole-program instruction and function-body storage unavailable to body helpers by construction.
- Preserve one implementation of every wire decoder.
- Resolve direct-call parameter modes from prepared declaration signatures rather than the callee's UIR body.
- Preserve existing declaration lifecycle, diagnostic order, inferred-error behavior, and source-ordered publication.
- Add focused tests for view provenance, body membership, decoder equivalence, and cross-body call contracts.

## Non-goals and anti-goals

- No physical per-declaration instruction arenas or instruction-ID remapping.
- No `InternPool` concurrency, read-only pool, type-query cache, or parallel scheduler.
- No incremental cache, persistent identities, module system, TIR/Flow redesign, or performance optimization.
- No public raw `&Uir` escape from `UirBody`.
- No compatibility `Deref<Target = Uir>` that would recreate whole-program access.
- No per-instruction copying or duplicate wire-decoder implementations.
- No new diagnostics or language semantics.

## Approaches considered

### Borrowed body views with separate preparation storage — selected

Preparation owns the whole UIR and body map. Body `Sema` owns resolved semantic tables and a restricted type-expression view. `PreparedSema` creates a checked body view for each declaration and passes it through `FuncCtx`.

This reuses validated ownership, avoids ID remapping, and makes the boundary enforceable while retaining the existing body-helper shape. The tradeoff is a broad mechanical migration and explicit storage separation in preparation.

### Body/pool context first

Replace body-helper `&mut Sema` parameters with a new body/pool context before partitioning UIR. This addresses mutable pool access earlier but changes 194 helper signatures across 20 files and entangles inferred errors, lazy nominal resolution, and result publication. UIR would remain whole-program. Defer this separate boundary.

### Physical per-declaration arenas

Copy each body's instructions and payloads into independent arenas and remap references. This gives independent storage but requires new reference, wire, span, declaration-key, and invalidation contracts. The incremental design does not yet require that cost or risk.

## Current structure

- `Sema` stores `&Uir`, `UirBodyMap`, global call-argument borrow metadata, resolved declaration state, and mutable pool/sink access.
- `PreparedSema` dereferences to that same `Sema`, so body helpers can read every UIR body and instruction.
- `UirBodyMap` already validates instruction ownership and gives each instruction a `BodySlot { body, local }`.
- `FuncCtx` already uses dense per-body instruction tables, but instruction and wire reads still go through `sema.uir`.
- Direct-call checking obtains callee parameter modes from `uir.func_bodies[callee_body]`.
- Local annotation resolution needs UIR type-expression nodes and child lists, but does not need the instruction arena or other function bodies.

## Design

### 1. Bind views to validated inputs

Extend `UirBodyMap` with the originating UIR identity when it is computed. Add a checked constructor such as `UirBodyMap::body(&self, uir, body_index) -> Result<UirBody, BodyViewError>`.

Construction rejects a map from another UIR and an out-of-range body. The view borrows both inputs immutably, so it cannot outlive or mutate them. UIR clones retain identity by the existing artifact contract; Sema still computes its map from the exact immutable UIR it holds, so this change does not claim content hashing or edited-clone detection.

`UirBody` contains only:

- the originating `&Uir`, kept private to core;
- its validated `&UirBodyMap`;
- the current body index and `&FuncBody`.

Its public API exposes current-body metadata, root statements, the dense instruction list, instruction/span reads, required instruction-wire views, and direct-catch metadata. It does not expose `func_bodies`, nominal declaration arrays, unrelated instructions, or the whole UIR.

Every instruction-based view operation establishes that the reference belongs to this body before decoding. A checked lookup supports focused foreign-instruction tests; convenience reads may panic with a clear internal-invariant message because Sema accepts only validated UIR. Do not silently decode a foreign or orphaned reference.

Keep decoder implementations in their existing wire modules. Core-only access to the underlying arenas is acceptable for implementing the same decoders after a membership check; it must not be visible to frontend body code. Avoid duplicate decode layouts.

### 2. Separate type expressions from executable UIR input

Introduce a borrowed core view over UIR type-expression nodes and child-list arenas. It supports the existing checked type-expression reads without exposing instructions or function bodies.

Body `Sema` retains this restricted view for local variable annotations and other type-expression queries. Nominal and signature preparation can use the same view through the larger preparation input.

The validated type-expression arena remains shared logical input. This PR does not physically partition annotation graphs by declaration.

### 3. Split raw preparation from body Sema

Introduce a raw preparation owner (name to match the implementation, for example `SemaPreparation`) that contains:

- the whole `&Uir` and optional validated `UirBodyMap` during construction;
- the existing body-level `Sema`, or the fields needed to construct it.

The type currently named `Sema` remains the body-helper target but no longer stores whole UIR, the body map, or program-wide call-argument metadata. Registration, nominal resolution, and signature resolution run through the preparation owner. Existing body-helper signatures can therefore remain `&mut Sema` without retaining a whole-UIR field.

`PreparedSema` retains whole-UIR access only for program-level scheduling and graph operations. It owns the validated map, creates the current `UirBody`, and calls `analyze_function` with that view. Program-level error-inference graph operations use `PreparedSema` or explicit program inputs; per-declaration operations continue through body `Sema` where no whole UIR is required.

The preparation wrapper may delegate resolved semantic operations needed during preparation. `PreparedSema` keeps its existing body-level deref compatibility, but that target no longer provides whole-UIR access.

### 4. Make `FuncCtx` consume the current body view

Construct `FuncCtx` with `UirBody`. Store the view in `FuncCtx` and route instruction, span, root-statement, wire, direct-catch, and body-map operations through it.

Migrate body-only helpers from `sema.uir` to the current body context. Helpers that currently accept only `&Uir` for constant evaluation or structural inspection accept the restricted body view instead. Program-level resolution and graph construction continue to use whole UIR explicitly.

Do not add a body method that returns the underlying whole UIR to make migration easier. A helper that genuinely needs another declaration's contract must receive that resolved contract explicitly.

### 5. Publish parameter modes in prepared signatures

Extend the prepared function-signature representation to retain parameter modes alongside parameter types. Signature resolution copies modes from each current UIR parameter before body analysis.

Direct-call checking reads callee modes from the resolved `FunctionSig` through declaration units. It no longer indexes `uir.func_bodies` for another declaration. Current-body parameter construction continues to use the current `UirBody` metadata and the resolved signature types.

### 6. Keep recovered call-argument metadata body-local

Replace the program-wide `call_arg_refs` table with a dense table owned by each `FuncCtx` and indexed through the current body's validated `BodySlot.local`. Construction scans only the current body's direct `Call` and `MethodCall` instructions and marks their direct arguments, excluding method receivers as today.

A positional unqualified `ErrorConstruct` that semantic recovery reclassifies as a call marks its arguments through the current `FuncCtx`, not through program-wide Sema state. Pass the context into that recovery path or return the recovered arguments explicitly; do not add a nominal-aware preclassification pass in this PR. `analyze_borrow` queries the same body-local table.

This preserves the existing lowercase-call and borrow diagnostics while confining recovery mutation to the body being analyzed. Eliminating the parser casing heuristic and recovery classification itself remains I-297 work. The per-body table is allocated and released with `FuncCtx`; no program-sized table is copied into each body.

## State-machine review

States remain `Unresolved`, `InProgress`, `Resolved`, and `Failed` per declaration, plus `PreparedSema.driven`.

Valid sequence:

1. Raw preparation validates UIR/body-map ownership, registers declarations, resolves nominals, and installs signatures including parameter modes.
2. `PreparedSema` starts undriven. Program-level graph construction and scheduling may read whole UIR.
3. Before a body enters `InProgress`, construct its checked view from the exact UIR/map pair. Invalid view provenance rejects preparation or triggers the existing internal-error path before publication; it must not leave a body half-published.
4. Body analysis receives only the current view and restricted type-expression storage. It produces provisional TIR as today.
5. Store and finalize the result, then mark `Resolved`; existing failure handling clears provisional TIR and releases dependents.
6. After all bodies finish, mark driven and publish source-ordered results through `finish`.

Nested body analysis remains forbidden. Repeated body entry, repeated driving, and early finishing retain their existing guards. There is no rollback of pool definitions and no resumable interrupted body analysis in this PR.

No new mutable publication state is introduced. View construction borrows immutable inputs; declaration units remain the sole owners of body lifecycle and TIR results.

## Verification

Core tests:

- Construct views for every body and compare metadata, roots, instructions, spans, direct-catch flags, and decoded wires with the original whole-UIR reads.
- Reject a body map paired with a different UIR, an invalid body index, a foreign instruction, an orphan instruction, and the reserved instruction zero.
- Exercise foreign-instruction rejection through both plain reads and a wire decoder.
- Confirm independent source-less UIR identities cannot exchange maps or views.

Frontend tests:

- Compile multiple bodies with similar shapes and verify no cross-body instruction or span reads occur through the checked view API.
- Cover direct calls with borrow, `move`, and `inout` parameters through prepared signature modes, including inferred-error callees and failed-callee recovery.
- Cover a positional unqualified error-construct candidate recovered as a lowercase function call with an `&` argument, plus an unrelated standalone `&` rejection; prove recovered call-argument marks do not leak between bodies.
- Preserve local annotation resolution, lazy `Utf8Error`, nested matches, destructuring, constant evaluation, and borrow-argument handling through existing focused suites.
- Retain all preparation-typestate, scheduler, diagnostic-order, recovery-TIR, and source-order publication tests.

Repository verification:

- `CARGO_INCREMENTAL=0 cargo test --workspace`
- `CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets`
- `cargo fmt --all --check`
- `./scripts/check_file_length.sh`
- `git diff --check`
- JIT and AOT execution of `examples/hello.ryo`, expecting exactly `Hello, World!` from each
- focused release ownership tests because cleanup regressions can be optimization-dependent
- CodeRabbit review and CodSpeed on the PR

Update the compiler guide, migration document, and I-299 to describe the completed borrowed-view boundary and the remaining pool and physical-partition work. Remove this temporary design document in the final implementation commit after its content is reflected in durable documentation.

## Builder decisions

- Exact type names and whether the preparation owner composes body `Sema` directly or uses a small intermediate input struct.
- The minimal set of body-view convenience methods and checked/error-returning API shape, consistent with existing UIR decoder conventions.
- Where the restricted type-expression view lives within `ryo-core/src/uir*`; prefer extending an existing responsible module over a catch-all module.
- How to share each decoder without exposing raw UIR to frontend code.
- Whether recovered candidates receive `&mut FuncCtx` directly or return their arguments for the caller to mark in the body-local table.

The builder check identified recovered positional error constructs as the one important unspecified dependency. Using body-local mutable metadata is my design call: it preserves current recovery behavior without semantic preclassification or cross-body mutation.

Any implementation deviation that restores whole-UIR access to body `Sema`, changes lifecycle transitions, or alters diagnostic/publication order requires re-review of this design.
