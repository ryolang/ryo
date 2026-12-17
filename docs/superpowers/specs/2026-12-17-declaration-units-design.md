# Declaration-keyed Sema units

## Intent

Establish the next bounded I-299 boundary: each function declaration owns its semantic-analysis lifecycle and products under its compilation-owned `DeclId`. This replaces Sema's separate whole-program signature, state, inference, and result tables before registration/type resolution is separated from body analysis in a later PR.

The change preserves Ryo's language behavior, UIR representation, diagnostic ordering, scheduler ordering, and TIR output ordering. It does not enable or claim parallel compilation.

## Current coupling

`Sema` currently stores:

- `declaration_ids.functions` plus a `DeclId -> body index` map;
- `signatures: HashMap<DeclId, FunctionSig>`;
- positional `decl_state`, `results`, and `inference` vectors;
- separate scheduler and error-inference code that repeatedly converts between declaration identities and body indices.

A declaration's signature, lifecycle, inference data, and emitted TIR therefore have no single owner. A positional lookup can silently select another unit if registration output is malformed, and every consumer must maintain the relationship among the tables.

## Goals

- Introduce one per-function declaration unit keyed by `DeclId`.
- Make unit lifecycle transitions and result ownership explicit.
- Keep source-order traversal and output separate from identity-based lookup.
- Reject duplicate declaration identities within one current-UIR batch rather than aliasing their analysis state.
- Preserve all existing diagnostics, inference behavior, and executable results.
- Add focused lifecycle, failure, identity, and ordering regression tests.

## Non-goals

- No physical UIR extraction, instruction remapping, or new wire format.
- No borrowed-UIR view API or per-body call-argument table in this PR.
- No separation of the shared `InternPool`, type-query caches, or concurrent interning.
- No parallel execution, persistent incremental cache, module system, TIR/Flow bundle, or language change.
- No performance optimization or claimed speedup.
- No redesign of the existing body scheduler beyond adapting it to declaration units.

## Approaches

### Declaration units — selected

Co-locate each function's current-UIR body locator, signature, lifecycle, optional inference state, and optional TIR result. A collection owns units in source order and indexes them by `DeclId`.

This creates a real ownership and state-machine boundary while leaving stable UIR handles untouched. Its follow-up is the Sema registration/body-phase split.

### Borrowed UIR input views only

Restrict instruction access per body but leave the parallel lifecycle tables intact. This is smaller but does not address the main mutable-state coupling.

### Physical UIR extraction

Clone and remap instructions, payloads, spans, and type expressions into body-owned arenas. This provides stronger isolation but has a much larger correctness and performance surface and still leaves the single-writer pool. Defer unless later caching requirements show that immutable shared backing arenas are insufficient.

## Representation

Add `ryo-frontend/src/sema/declaration.rs`, responsible for semantic declaration units and their lifecycle. It owns the existing `DeclState` and `FunctionSig` definitions plus these new types:

```rust
struct DeclarationUnit {
    decl: DeclId,
    body: u32,
    signature: Option<FunctionSig>,
    state: DeclState,
    inference: Option<InferenceState>,
    result: Option<Tir>,
}

struct DeclarationUnits {
    units: Vec<DeclarationUnit>,
    by_decl: HashMap<DeclId, usize>,
}
```

`body` is the current-UIR body index, not a compilation-wide identity. Convert it to `usize` only for arena indexing. `DeclarationUnits::get` and `get_mut` use `DeclId`; source-order iteration uses the private vector. The existing `DeclarationIds` remains the registration artifact because it also carries nominal identities.

The constructor consumes registered function IDs in current-UIR order. Registration already rejects duplicate registration keys; the constructor also rejects a repeated `DeclId` defensively so its lookup cannot alias two body slots. Cover that guard with a direct constructor unit test, and cover the existing synthetic-UIR registration rejection separately. Initialization failure leaves no analyzable units and follows the existing early-return path.

`signature` starts absent and is populated exactly once during the existing signature-resolution pass. `inference` remains absent for programs without inferred unions, preserving the current fast path. It is initialized only when inferred scheduling is required. `result` remains absent until body emission.

The shared UIR, `InternPool`, declaration context, diagnostic sink, name-resolution registry, nominal tables, and current call-argument table remain in `Sema`. This PR does not misrepresent them as body-local.

## Lifecycle and ownership review

### States and entry conditions

- **Registered:** a unit has a valid unique `DeclId` and current body locator; no signature, inference state, or TIR exists.
- **Signature-resolved:** the unit has its explicit or inferred signature and remains `DeclState::Unresolved` for body scheduling.
- **InProgress:** body analysis has entered through the existing nonrecursive driver. Re-entry returns without starting another analysis, matching current behavior and the active-body regression guard.
- **Resolved:** body analysis and any inferred-union finalization have completed, and the unit owns its final TIR.
- **Failed:** registration-independent semantic failure, recursive inferred-signature rejection, or body/finalization failure prevents publication. The unit retains signature and inference metadata needed for diagnostics and dependency recovery but owns no publishable TIR.

### Valid transitions

```text
Registered -> Signature-resolved -> InProgress -> Resolved
                                      |    |
                                      |    -> Failed
                                      -> Failed before body scheduling
```

More precisely, `DeclState` continues to represent body state; signature presence is a prerequisite established by the preceding whole-program signature pass. Recursive inferred components transition from `Unresolved` to `Failed`. Body analysis transitions `Unresolved -> InProgress -> Resolved`, with `InProgress -> Failed` available during analysis and finalization.

### Guards and failure cleanup

- Signature insertion requires an absent signature and does not alter body state.
- Starting a body succeeds only from `Unresolved`; `InProgress`, `Resolved`, and `Failed` do not start nested work.
- Storing a body requires `InProgress` and no prior result.
- Inferred finalization runs while the unit is still `InProgress`, after its unoptimized TIR is available for deferred-coercion patching.
- Successful completion requires a stored result and moves to `Resolved`.
- Failure clears the result and prevents later publication. Failed dependencies continue to release callers through the existing scheduler.
- Result collection consumes units in current-UIR source order and never iterates the `DeclId` map.
- No unit is removed or reused during a run. There is no rollback to `Unresolved`, nested body entry, or concurrent transition.

Fields and transition operations are private to the declaration-unit module. Consumers use narrow accessors rather than independently mutating parallel tables.

## Consumer migration

- `Sema::from_declaration_context` constructs `DeclarationUnits` after validated registration and replaces `decl_state`, `body_slots`, `signatures`, `results`, `inference`, and the separate registration-error marker with the unit collection and its initialization status.
- `resolve_signatures` computes through the existing shared resolver, then installs each unit's signature once.
- `drive` and `resolve_decl` use unit state and explicit transition methods. Scheduler node IDs remain current-UIR body indices at the graph boundary.
- `error_inference.rs` accesses signature, state, inference, and result through the same unit. Clone small dependency and deferred-work lists before mutable calls, as today, rather than holding multiple mutable unit borrows.
- `call.rs` reads callee signatures and body parameter modes through unit accessors.
- Result and inferred-signature collection preserve source order and existing warning behavior.
- Tests that intentionally inspect Sema internals migrate to unit accessors; production behavior does not depend on test-only active-body state.

## Verification

Add regression coverage for:

1. Unit construction in source order with independent same-named declarations and distinct `DeclId` values.
2. Direct constructor rejection of a duplicated `DeclId`, plus the existing synthetic-UIR registration-key rejection without TIR publication.
3. Signature installation and the valid `Unresolved -> InProgress -> Resolved` transition.
4. Rejected re-entry and repeated completion without nested analysis or duplicate results.
5. Failure before scheduling and failure during finalization, including result removal and dependent release.
6. Inferred and non-inferred programs, recursive inferred rejection, diamond dependencies, deferred coercions, and callers of failed bodies.
7. Source-order TIR and inferred-signature output independent of identity-map iteration.
8. Existing declaration identity, source revision, JIT/AOT, and error-inference suites.

Run the full workspace tests, Clippy with warnings denied, formatting, file-length, diff, release ownership checks, real JIT/AOT smoke, and CodeRabbit review. Use CodSpeed as the compile-time performance gate; investigate any double-digit tracked regression rather than adding local optimization work speculatively.

## Documentation and remaining I-299 work

After implementation, update the compiler guide and migration document to describe declaration units and their lifecycle. Narrow I-299 to the remaining registration/type-resolution phase split, read-mostly body analysis, UIR input-view or physical-partition decision, and any later per-body bundles. Do not close I-299 in this PR.

The temporary design and implementation-plan artifacts remain available for review during development and are deleted when this stage lands, consistent with the preceding migration stages.

## Builder decisions

The builder may choose narrow accessor names and the exact private transition helpers needed to avoid borrow conflicts. The builder may keep graph algorithms indexed by current body number at their boundary. These choices must not reintroduce public positional mutation, change diagnostic order, or expose inference state for programs that do not need it.
