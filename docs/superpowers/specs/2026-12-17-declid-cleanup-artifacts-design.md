# DeclId-keyed cleanup artifacts

**Status:** Draft — temporary migration design; delete after the bounded change lands.

## Intent

Make declaration identity, rather than vector position, associate each function's cleanup artifact with its typed body and Flow. This is the first small PR for I-299. It removes one global index-coupled structure without combining it with UIR partitioning or Sema restructuring.

## Current behavior and defect

`OwnershipSidecar.functions` is a `Vec<FunctionSidecar>`. Ownership pushes one entry while iterating TIR and Flow in order. Backend preparation and Flow display zip the three vectors and index cleanup by body position. The cleanup entry's compatibility name is only a debug-build alignment check. Its content and Flow stamps validate an entry after selection, but selection itself depends on every consumer preserving the same order and filtering.

TIR bodies already carry compilation-owned `DeclId`s. Backend validation already rejects duplicate body IDs. Cleanup entries already validate their exact TIR content and Flow identity through `FunctionSidecar::require_flow`.

## Goals

- Store each function cleanup artifact under its `DeclId`.
- Drive deterministic ownership, display, and backend order from TIR source order; never iterate a hash map to determine output order.
- Reject duplicate publication, missing cleanup, extra cleanup, and cleanup selected for the wrong declaration.
- Retain exact content and Flow validation after keyed lookup.
- Adapt synthetic fixtures to explicit declaration keys where needed.
- Add regression coverage for reordered bodies, missing artifacts, duplicate declarations, and stale or foreign cleanup.
- Update stale positional-alignment documentation and comments.

## Non-goals

- Partitioning whole-program UIR or changing AstGen.
- Splitting signature/type registration from per-body Sema analysis.
- Introducing per-body TIR/Flow bundle types.
- Parallel compilation, incremental caches, concurrent interning, or module syntax.
- Changing cleanup decisions, ownership semantics, diagnostics, generated code, or the language specification.
- Performance optimization beyond avoiding new whole-program traversal.

## Approaches considered

### Selected: key only cleanup by DeclId

Replace the positional sidecar vector with declaration-keyed storage and checked lookup. Keep TIR and Flow slices and their existing one-to-one validation for this PR.

Tradeoff: this leaves TIR/Flow positional alignment and the larger I-299 representation work for later PRs, but creates a small independent verification boundary.

### Rejected for this PR: keyed per-body bundles

Package TIR, Flow, and cleanup together immediately. This gives a stronger unit but rewrites most pipeline and backend APIs at once and makes regressions harder to isolate.

### Rejected for this PR: partition UIR first

Start with per-declaration compiler inputs. This addresses the largest representation but leaves positional cleanup in place and touches AstGen, registration, body mapping, inference, and scheduling in one risky diff.

## Representation and APIs

`OwnershipSidecar` will own private `HashMap<DeclId, FunctionSidecar>` storage. `DeclId` already includes compilation-context identity and implements `Hash`, so equal local indices from different contexts cannot collide.

Provide narrowly scoped operations for:

- inserting one artifact under a declaration and rejecting a duplicate key;
- looking up a shared artifact by `DeclId`;
- mutable lookup while constructing or deliberately corrupting a test artifact;
- length and emptiness checks needed for complete-batch validation.

Published `CleanupProgram` and `BackendReady` continue exposing only shared cleanup references. Mutable access to an owned sidecar remains possible before publication and in low-level fixtures; the transition types, not global interior mutability, define the publication boundary.

Production consumers must look up cleanup through `tir.decl`. No production code may depend on hash-map iteration order. The compatibility name remains diagnostic metadata, not an identity key.

## Phase boundaries

### Ownership construction

Ownership continues validating one Flow per TIR and iterating them in source order. It inserts each completed `FunctionSidecar` under `tir.decl`. A duplicate declaration aborts analysis instead of replacing an existing artifact. If body analysis fails, no partially built `CleanupProgram` is published.

### Frontend backend transition

For each TIR/Flow pair, require the cleanup entry for `tir.decl`, then run `FunctionSidecar::require_flow(tir, flow)`. Require the number of cleanup artifacts to equal the number of bodies so filtered or augmented batches cannot retain hidden extras. Existing source, declaration, binding, type, call, and provenance checks remain unchanged.

### Raw backend input and body preparation

`require_backend_input` repeats keyed lookup, complete-batch validation, and `require_flow`; raw low-level callers do not inherit the frontend transition's guarantees. Duplicate TIR declarations remain an error. `CheckedInputs::prepare_body` resolves cleanup through the current TIR's declaration and returns a validation error rather than indexing or panicking if the entry is absent.

Flow display uses the same keyed lookup and reports an error for missing or incompatible cleanup instead of silently truncating zipped input.

## State machine review

States are **Building**, **Published**, **BackendReady**, and **CheckedBody**.

- Building: ownership exclusively owns and mutates the sidecar. Entry to Published requires successful whole-unit analysis and unique declaration keys.
- Published: `CleanupProgram` exposes shared artifacts. Entry to BackendReady requires source-clean input, complete declaration-keyed cleanup, and current compatible artifacts.
- BackendReady: shared context and artifacts remain borrowed. Entry to CheckedBody repeats raw-input checks and resolves cleanup by the body's `DeclId`.
- CheckedBody: one body retains exact TIR, Flow, and cleanup references through emission.

Early returns and duplicate/missing/stale artifacts abort the current transition; they do not publish a partial next state. There are no reentrant mutations or rollback of already-published declarations. Rejected construction or validation simply drops the private partial sidecar or returns the existing error. `DeclId::NONE` remains limited to low-level synthetic fixtures and is still invalid in executable backend publication.

This is an internal representation change only; no language state or semantics are affected.

## Regression coverage

Add or adapt tests at the owning boundaries:

1. Sidecar insertion rejects a second artifact for the same `DeclId` without replacing the first.
2. Two same-named bodies with distinct IDs retain independent cleanup entries.
3. Reversing TIR and Flow together still selects each body's own cleanup; a name- or position-based implementation fails this test.
4. A missing declaration key and an extra unmatched artifact are rejected in release-capable validation.
5. Duplicate TIR declarations are rejected without manufacturing a duplicate positional sidecar.
6. Cleanup carrying a different content or Flow stamp is rejected after successful key lookup.
7. Existing JIT/AOT behavior and Flow display remain unchanged.
8. Existing ownership and backend fixtures use declaration-keyed accessors rather than body indices.

Run the release-only ownership tests as well as the ordinary debug suite so configuration-gated consumers are compiled.

## Verification

- Focused core, frontend, backend, and malformed-artifact tests.
- `CARGO_INCREMENTAL=0 cargo test --workspace`
- Release-profile ownership cleanup tests and the release-only dead-store regression.
- `CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets`
- `cargo fmt --check`, `./scripts/check_file_length.sh`, and `git diff --check`
- CodeRabbit review and resolution of valid in-scope findings.
- Real JIT and AOT hello-world execution with matching output.
- CI, including macOS, sanitizers, and CodSpeed. Any tracked double-digit regression requires investigation or an explicit decision.

## Documentation and issue lifecycle

Update `ryo-core/src/ownership.rs`, backend input documentation, `docs/dev/guide_compiler.md`, and `docs/dev/architectural_fixes/pipeline_migration.md` to describe declaration-keyed cleanup rather than positional sidecars.

Keep I-299 open. Its remaining work is per-declaration UIR/input partitioning, separating signature/type registration from read-mostly body analysis, and evaluating TIR/Flow body bundles where they help those boundaries. Parallel execution and performance work remain later consumers, not parts of this PR.
