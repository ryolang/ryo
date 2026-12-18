# Sema preparation typestate

## Intent

Establish the next bounded I-299 boundary: declaration registration, nominal resolution, and signature resolution must complete before function-body analysis, and body driving must complete before result publication.

The current methods implement that order procedurally, but the raw `Sema` type also exposes body-driving and result-collection operations. This stage makes the order a property of the API while preserving all language behavior, diagnostics, declaration units, scheduler behavior, and existing expression helpers.

## Goals

- Introduce a `PreparedSema` type that is available only after declaration and signature preparation succeeds.
- Allow body driving only through `PreparedSema`.
- Publish a `SemaReport` only after body driving has completed, including failed-body cleanup and dependent release.
- Preserve lazy `Utf8Error` registration and layout during otherwise read-mostly body analysis.
- Preserve declaration-unit state transitions, source-order output, warning buffering, and recovery TIR.
- Add boundary and regression tests for valid and invalid transitions.

## Non-goals

- No read-only `InternPool`, concurrent interning, type-query cache, or parallel execution.
- No physical UIR extraction, borrowed-UIR view API, or per-body TIR/Flow bundle.
- No wholesale migration of expression helpers to a new body-context type.
- No language, diagnostic-message, or scheduler-algorithm change.
- No performance optimization or speedup claim.
- Do not close I-299.

## Approaches

### Preparation typestate — selected

Introduce `PreparedSema` and a private `driven` flag. Move body driving and publication onto that type. Existing expression code continues to operate on `Sema` through zero-cost deref compatibility.

This creates a real phase-entry and publication boundary with a contained diff. It does not claim that shared nominal tables or the pool are read-only.

### Full resolution/body-context split

Move resolution tables into one context and migrate expression analysis to a separate body context. This provides a stronger read-mostly API but touches most Sema modules and still needs explicit mutation for inferred types and lazy `Utf8Error`. Defer until the preparation boundary is established.

### UIR input views first

Advance per-declaration UIR partitioning while leaving preparation procedural. This does not satisfy the selected phase-boundary dependency.

## Representation and ownership

Add `ryo-frontend/src/sema/preparation.rs` to own phase composition, the prepared type, body driving, and publication:

```rust
pub(super) struct PreparedSema<'a> {
    sema: Sema<'a>,
    driven: bool,
}
```

`Sema::prepare(self) -> Option<PreparedSema>` consumes raw Sema and performs, in order:

1. The existing registration/body-map validity check.
2. `resolution::declare_and_define`.
3. `resolve_signatures`.

A failed step returns `None` and produces no body analysis or report, matching the existing early-return behavior. Diagnostics already emitted into the sink are preserved. Consuming raw Sema prevents reuse of partially prepared analysis state.

`PreparedSema::drive(&mut self)` contains the existing non-inferred and inferred body scheduler paths. It rejects a second drive, runs all bodies or their failure recovery, and sets `driven` only after unresolved-body stall handling and dependent release finish.

`PreparedSema::finish(self) -> SemaReport` requires `driven == true`. It collects inferred signatures and buffered warnings before consuming declaration units in current-UIR source order, then returns the same report shape as today. Consumption prevents repeated publication.

Move `resolve_decl` and the body-cycle `require_decl` helper to the prepared implementation. Keep `analyze_function`, expression analysis, declaration units, and existing inference algorithms unchanged. `Deref<Target = Sema>` and `DerefMut` provide zero-cost compatibility for those helpers and for tests that inspect prepared state. This compatibility is not a read-only guarantee; raw Sema has no body-driving or report-publication methods after the migration.

## State-machine review

```mermaid
stateDiagram-v2
    [*] --> Unprepared
    Unprepared --> Prepared: registration + nominal + signature resolution succeeds
    Unprepared --> Closed: any preparation step fails
    Prepared --> Driven: drive completes body and failure handling
    Prepared --> Closed: finish rejected before drive
    Driven --> Published: finish consumes prepared analysis
    Driven --> Closed: repeated drive rejected
    Closed --> [*]
    Published --> [*]
```

Here **Closed** means no body analysis or publication occurs. A rejected transition is an internal programmer-error assertion, not a user diagnostic. Ordinary source errors continue through the existing diagnostic and recovery paths.

### Prepared-state invariants

- Every registered function has a declaration unit and a resolved signature.
- No body has entered analysis yet.
- Nominal tables are prepared for body reads; lazy `Utf8Error` remains an explicit exception.
- `driven == false`.

### Driven-state invariants

- Every declaration unit is `Resolved` or `Failed`.
- Successful and recovery units own their final TIR; failed units publish none.
- Inferred finalization and deferred-coercion patching have finished where required.
- Dependents have been released, including after finalization failure.
- `driven == true`.

### Nested, early, and failure paths

- A second `drive` is rejected before revisiting bodies.
- `finish` before `drive` is rejected rather than publishing provisional TIR.
- Existing per-declaration re-entry guards remain unchanged.
- A preparation failure returns `None`; it does not roll back the compilation context's already-advanced nominal definitions, matching current behavior.
- Body or inference failure does not prevent `drive` from completing dependent recovery, so `finish` remains valid.
- A panic unwinds without calling `finish`; no report is fabricated.

## Consumer migration

- `Sema::run_with_declaration_context` becomes `prepare -> drive -> finish`; early preparation failure returns an empty report as before.
- Tests that manually call `declare_and_define`, `resolve_signatures`, and then `drive` migrate to `Sema::prepare` when they exercise the full pipeline.
- Tests focused on raw nominal or signature resolution may remain on raw Sema and call those stage-specific methods directly.
- Tests that seed inference fixtures use prepared Sema through deref compatibility, preserving their current setup and assertions.
- Existing call, error-inference, expression, and declaration-unit production modules require no type migration.

## Verification

Add regression coverage for:

1. Preparation installs every function signature without entering body analysis.
2. `drive` transitions prepared analysis to the driven state and `finish` publishes source-ordered results and warnings.
3. Registration or nominal-resolution failure returns `None` and no TIR.
4. `finish` before `drive` is rejected.
5. A repeated `drive` is rejected.
6. Body/finalization failure still completes dependent recovery and permits `finish`.
7. `Utf8Error` remains lazy after preparation: first use registers and lays it out; repeated use preserves its identity.
8. Existing declaration identity, error inference, recursive rejection, same-name, scheduler-order, JIT/AOT, and source-revision suites.

Run workspace tests, Clippy with warnings denied, formatting, file-length, diff, release ownership checks, real JIT/AOT smoke, CodeRabbit, and an independent whole-branch review. CodSpeed remains the performance gate when the PR opens.

## Documentation and remaining work

Update the compiler guide, migration document, and I-299 to record the preparation typestate and publication guard. Remaining I-299 work is the deeper read-mostly body-context/pool split, UIR input partitioning, and any later per-body bundles or caches. Parallel execution remains a later consumer.

Temporary design and plan artifacts remain through final review and are deleted before the branch is offered for integration.

## Builder decisions

The builder may choose narrow helper names for preparation failure and report collection. The builder may keep raw-Sema stage-specific tests where they test nominal or signature resolution rather than full body analysis. These choices must preserve diagnostics and must not reintroduce raw-Sema body-driving or publication methods.
