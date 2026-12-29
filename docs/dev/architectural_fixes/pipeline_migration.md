**Status:** Implementation (current Flow migration)

# Compiler Pipeline and Flow IR Migration (Draft — v0.2+)

This document records the current compiler structure, the target pipeline,
and the steps that connect them. The target preserves Ryo's language semantics.
The [roadmap](../implementation_roadmap.md) owns feature delivery and milestone status.

## Scope and terminology

UIR is the untyped intermediate representation. TIR is the typed,
source-oriented representation produced by semantic analysis (Sema).
Flow IR is Ryo's typed execution representation. It defines executable control
flow, storage identities, ownership operations, and cleanup before Cranelift.
Use **Flow IR** in documentation and `Flow` in code.
It serves the same architectural role as rustc's mid-level MIR.
The name avoids confusion with a target-specific machine representation.

Just-in-time (JIT) compilation executes generated code in the host process.
Ahead-of-time (AOT) compilation emits a standalone executable.
ABI means application binary interface.

The target keeps flat arenas, compact typed indices, and Cranelift.
Ryo does not need another instruction-selection or register-allocation layer.
Cranelift already provides those services.

The immediate migration covers Flow IR, ownership, cleanup, and backend emission.
Comptime, generics, inlining, shared ownership, and concurrency have later
implementation work. Their boundaries belong in the architecture now.
This document does not authorize new language semantics or syntax.

### Arena structure across stages

Flat arenas and compact typed indices remain the storage principle for Ryo's IRs.
Each representation has a layout suited to its role.
The target does not require every stage to copy Zig's instruction encoding.
Arena storage is compatible with explicit control flow and ownership contracts.

| Stage | Storage contract |
|---|---|
| AST | Typed node arenas, indexed children, and side arenas for lists |
| UIR | Flat untyped instruction arena with indexed operands and side payloads |
| TIR | Per-function typed instruction arena with indexed operands and side payloads |
| Flow IR | Per-function indexed blocks, steps, places, and terminators |
| Ownership and effects | Analysis tables associated with body-local instruction, place, or block identities |
| Comptime | Evaluator frames and allocations with explicit lifetimes; successful results enter interned constant storage |
| Monomorphization | Separate concrete instance bodies with references preserved or remapped under a defined clone/lowering contract |
| Cleanup and optimization | Transform or rebuild Flow arenas while preserving reference validity and invalidating affected analyses |
| Cranelift | Cranelift's own indexed IR and backend representations |
| Linking | Objects, symbols, relocations, and native artifacts |

Each verified Flow version is immutable and uses cleanup sidecars. Flow owns typed operations and `ValueId` operands, explicit `Join`/`JoinArg` records, and source provenance. Availability uses dominator-tree intervals and step order rather than TIR's single-parent forest. `Flow::try_build` verifies availability before publication. Transformations build a new version and publish it only after operand, edge, join, read, and mutation validation succeeds; failed transformations leave the previous verified version usable. Ownership analyzes verified Flow through `ValueId` operation views and places. Cleanup `DropOp` targets and positions use `ValueId`s. Backend still consumes TIR and rejects changed execution until its Flow migration, rather than emitting the original TIR.

Each value has a complete use-site table. `UseSite` records each operand occurrence, terminator use, and join argument. Repeated uses by one consumer remain distinct entries. `statement_root` maps each value to its enclosing statement. Construction and every successful transform rebuild these tables with the graph, instruction locations, and read/write facts. Publication fails as one transaction. A failed transform leaves the original tables and verified Flow available.

That implementation does not restrict the target to immutable executable bodies.
Inlining, specialization, and cleanup elaboration need explicit clone and mutation contracts.
Cloning a complete body can preserve local indices, but external identities and
interned references must remain compatible with the destination context.
Combining bodies or rebuilding arenas requires reference remapping or a proved stability rule.
Update side payloads, source provenance, and analysis tables with those references.
Never apply an old side table to a new body merely because its indices fit.
Cached published artifacts remain immutable or explicitly versioned as described below.

## Current pipeline

The current migration implements the supported single-instance pipeline.
Future features in the target pipeline below retain their separate boundaries.
Verification evidence belongs in [pipeline_regression_checks.md](pipeline_regression_checks.md).

```mermaid
flowchart TD
    A[Source, AST, unresolved UIR] --> B[Sema resolution and typed bodies]
    B --> C[Frontend BuiltProgram: TIR and Flow]
    C --> D[AnalysisReady: compatible bodies and layouts]
    D --> R[Flow return validation]
    R --> E[CleanupProgram: ownership, drops, transfers, promotion lifetimes]
    E --> F[BackendReadyBody: resolved cleanup storage]
    F --> G[Target ABI and firing maps]
    G --> H[Cranelift emission]
    H --> I[JIT execution or AOT object and linking]
```

`CompilationContext` owns the source database, the sole declaration table, and the `InternPool`
used by executable compilation. Scoped source/pool and declaration/pool borrows keep phase
access disjoint. High-level Sema and backend preparation accept only the context, not an
independently supplied pool. Source revisions retain the same pool and historical types.
Each `SourceId`
identifies one immutable source revision in one context; `get` resolves retained revisions,
while `require_current` rejects stale input. Source text and display paths are independent,
and wrong-context handles are rejected even when their local revision indices match.

AstGen performs structural AST-to-UIR lowering only. Unresolved UIR keeps the program-wide
instruction, extra, and span arenas, and adds flat side arenas for spanned `TypeExprId` nodes and
their children. Parameter, return, variable, and nominal-field annotations refer to those nodes.
Nominal declarations contain source names, attributes, forms, and unresolved fields rather than
resolved `TypeId`s. Variant, error, and match candidates retain source names and forms, argument
order, and named selectors. AstGen does not define nominal layouts, check type cycles, resolve
variant or error identities, or select method/call fallbacks. Sema owns all of those decisions and
produces resolved TIR.

Before declaration registration, UIR validation checks every type-expression handle and child
range, rejects type-expression cycles, and verifies variable, parameter, return, and nominal-field
annotations. `Uir::compute_body_map` then performs a checked iterative traversal from every function
body's roots through every inline and wire-encoded child. `UirBodyMap` records an optional
`BodySlot { body, local }` per global instruction and a deterministic dense instruction list per
body. Same-body revisits reuse their original slot, orphans remain unowned, and cross-body
references or malformed children return an error. Any invalid type expression or instruction
ownership emits an internal diagnostic and prevents declaration registration and TIR emission.
Sema sizes each `FuncCtx` instruction map to its body and indexes it by the dense local slot. The
identity-bound `UirBody` view checks body and instruction membership before decoding. Recovered
call-argument facts live in a dense `FuncCtx` table for the current body. The direct named-call
graph scans exact body membership through prepared views, not arena-order ranges. Adding a UIR
child shape requires extending this checked traversal and its regression coverage.

`CompilationContext::register_declarations` registers functions, structs, enums, declared errors,
and error families in one atomic batch before name resolution. A `DeclId` combines the context
identity with a declaration-table index in the shared ID space. Registration keys include the
declaration kind. Sourced keys add the source revision and declaration span; source-less keys add
stable UIR identity and the per-kind UIR index. Result arrays retain the current UIR slots when IDs
replay from an earlier batch. Function IDs allocate first in UIR order, followed by nominal IDs in
source order. Sema uses an explicit `DeclId -> current body slot` map rather than treating the
context-global index as a body index.

Registration validates pool identity, source handles, and error-family links before staging or
capacity reservation. Function declaration spans must also be current, preventing stale mixed-source
bodies from driving nominal mutation. Declaration names, nominal fingerprints, and replay conflicts are checked
during staging. Validation completes before commit; a rejected batch rolls back its staged entries
and consumes no IDs, although buffer capacities may remain larger. Canonical
name bytes live in one table-owned arena with a range per declaration. Function replay compares
kind, name, and span; signature or body changes alone do not change its fingerprint.
Nominal entries additionally carry a canonical metadata fingerprint over attributes, fields,
variants, payload forms, family member slots, and type-expression structure. Names hash by text rather than
pool-local `StringId` values, and family fingerprints do not depend on per-run error positions.
Each family fingerprint also includes its linked members' stable registration keys in member order.
Replacing a member with another declaration conflicts; reordering the same sourced declarations replays.
Changed nominal metadata for one registration key is a conflict even
when its name and span match. Entries,
fingerprints, name ranges, bytes, and mappings are staged until the whole batch validates. A conflict
or invalid handle leaves entries and mappings unchanged and consumes no IDs; buffer capacities may
remain larger after rollback. Replaying equal metadata through
another pool returns the original IDs. Independent source-less UIRs receive distinct IDs, and replay
of one UIR preserves them. A new source revision allocates fresh IDs while old revisions remain
available for diagnostics. Duplicate spellings receive distinct IDs with the existing first-wins
lookup and duplicate-definition diagnostic. `Utf8Error` uses a reserved intrinsic key and registers
lazily on first resolution.

`sema/resolution.rs` rejects UIR containing stale nominal declaration sources before declaration
registration, resolver state, or layout state, so historical replay cannot displace current types. It then declares
nominal shells and resolves their fields and layouts with explicit pending/in-progress/defined/failed
states keyed by `DeclId`. Resolver side tables map current nominal
declaration IDs to dense local slots rather than allocating across the compilation's historical ID
range. `InternPool` uses one `DeclId -> TypeId` map for structs, enums, declared errors, and error
families, so equal names with different declaration IDs have different types and independent layout
entries. Retained artifacts remain publishable only while their required sources and reachable
nominal types are current; a later analysis alone does not force a rebuild. Physical layouts may be identical
when fields and flags match. Every error-family slot has exactly one explicit declaration claim;
membership is never inferred from spelling alone. Error-set match dispatch selects the resolved
member `TypeId` rather than the first display-name match. Canonical names remain lookup inputs and
diagnostic labels. Replaying equal layout metadata returns the current `TypeId`; changed resolved
metadata allocates a fresh `TypeId` without mutating the old layout, even when the `DeclId` is
unchanged. Old artifacts retain their original field types. A failed pass returns the error sentinel
instead of publishing an old layout as its result. The pool may retain the last successful mapping
for retained artifacts, but a failed run does not roll back definitions already advanced, so an older
artifact can still become non-current. Family aliases receive declaration-specific `ErrorSet`
identities at every arity, while structural sets retain independent canonical identities. Alias and
explicit-set compatibility compares canonical members rather than `TypeId` equality, including
recursively through anonymous-struct fields. Composite and inferred sets intern immutable family
dependency snapshots containing the declaration, exact family `TypeId` revision, and canonical
members. Restoring earlier members therefore does not restore an older dependency snapshot.
Backend publication validates those exact revisions and direct nominal types, rejecting retired or
redefined families without invalidating member-specific or purely structural artifacts.
`join_compatible` merges dependencies from compatible match arms using an explicit work stack and
caches completed type pairs. One family revision is enforced across the whole join, including
unchanged nominal fields, so conflicts are rejected and arm order cannot drop family identity or
repeat shared-subgraph work. Compatibility and backend ABI comparisons use explicit stacks with visited-pair tracking as
well. `inout` error-union arguments retain their original storage rather than value-coercing into
temporaries.
Error-family member types are published only after member definition succeeds, and failed
family lookups return the error sentinel rather than an empty error set. `Utf8Error` is laid out on
first name resolution. Empty nominal programs
skip resolver allocation. Acyclic declarations use dependency post-order so valid layouts are
constructed once per resolution pass; cycles and
duplicate-field units return to the declaration-kind-ordered work-stack resolver, preserving
diagnostic order and `InfiniteSize` behavior. Resumable declarations retain per-field progress and accumulated failure
state, and each cycle is diagnosed at most once per declaration field and dependency. Type-expression
collection and resolution use explicit stacks rather than the Rust call stack. Error-family member
links preserve first-wins lookup and a lexically ordered owner index. Sema resolves every parameter
and return signature before body scheduling. Programs without inferred unions analyze directly in
source order without inference or scheduler allocation. Inferred programs build the exact
direct-call graph and reject recursive components containing inferred unions before body analysis.
`DeclarationScheduler` tracks pending counts and dependents, releases ready bodies in deterministic
source order, and releases dependents of failed components into ordinary diagnostic-only recovery.
A body is marked resolved only after its TIR and any inferred union and deferred coercions are
complete. Reading an inferred callee requires its final union or failed state; body analysis never
recursively enters another declaration. Completed results return in current-UIR source order, and
unresolved or failed artifacts cannot reach backend publication.

`sema/declaration.rs` owns source-ordered declaration units with a private `DeclId` lookup.
Each unit owns its current-UIR body locator, source name, span, signature, lifecycle, optional
inference state, and optional TIR result. Signatures include parameter types, parameter modes, and
return types. Signature installation precedes body entry; successful resolution requires a stored
result, and failure clears provisional TIR before dependent recovery. Programs without inferred
unions leave inference storage unallocated. Identity lookup never determines diagnostic,
inferred-signature, or result order. This separates per-declaration analysis ownership without
claiming parallel execution. Deeper pool separation and physical UIR partitions required by
incremental contracts remain I-299 work.

`sema/preparation.rs` gives `SemaPreparation` ownership of whole UIR, its optional body map, and
body `Sema`. Body `Sema` reads annotations through a restricted `UirTypeExprView` and has no
whole-UIR or body-map storage. `prepare` consumes `SemaPreparation` and produces `PreparedSema`
only after registration/body-map validation, nominal resolution, and signature resolution succeed.
`PreparedSema` owns the exact UIR/map pair and creates checked `UirBody` views for body analysis
and graph construction. `drive` runs once and completes body analysis, inferred finalization,
unresolved-body handling, and dependent recovery before marking analysis as driven. `finish`
requires driven analysis and consumes it to publish source-ordered TIR, inferred signatures, and
buffered warnings. Existing expression helpers and lazy `Utf8Error` behavior are unchanged; the
pool is not read-only. Deeper read-mostly body-context and pool separation remain I-299 work.

Each TIR body owns a `BindingTable` (`ryo-core/src/binding.rs`). `BindingId` and semantic `ScopeId`
are dense body-local `u32` handles. The enclosing body, its `DeclId`, and the artifact boundary give
those handles provenance; a raw ID is not a compilation-wide identity. Each entry records name, type,
kind, scope, and span.

Sema allocates parameter IDs first in declaration order. It resolves an initializer before introducing
the new binding, mints fresh IDs for shadowing, and reuses IDs for assignment and `inout`. Generated
temporaries and pattern, match, and destructure bindings receive the same metadata. TIR operations
and wires carry `BindingId`; within TIR, names remain resolution inputs and diagnostic metadata
rather than identity keys.

The frontend owns Flow construction and ownership analysis in
[`pipeline.rs`](../../../ryo-frontend/src/pipeline.rs).
The driver shares these transitions across JIT, AOT, and IR inspection.
Every span carries its `SourceId` or an explicit source-less sentinel through AST, UIR,
TIR, and Flow. UIR/TIR match wires preserve both source-handle words and offsets.
Diagnostic rendering resolves primary and secondary labels through the source database,
with an Ariadne cache and byte-to-character table per referenced revision. Source-less
diagnostics never borrow the first registered filename, and invalid spans become internal
compiler errors. Partial artifacts remain inspectable after source errors. Such errors block backend preparation.

Typed bodies, Flow versions, and layout contexts carry process-local identities. Every TIR body
records its `DeclId`. Sema-built TIR also records its producer pool identity, included in its
representation stamp. `BuiltProgram` requires an exact producer-pool match from every body before
constructing Flow. It also validates every call name's pool bounds and UTF-8 before Flow can
resolve it, returning failures through the analysis error path. Publication validates every tag's
payload variant, text and byte-string handles, top-level roots, def-before-use edges, and tree shape.
Literal, destructure, and match metadata is checked against resolved layouts. Ordinary field-bounds
validation covers operand-reachable projections; unevaluated owner tokens retain their separate
provenance checks. Unbound synthetic bodies are
rejected there and remain usable only in low-level
tests outside this transition. A direct user-call payload starts with the callee's
context and local ID, then retains the compatibility name, argument count, arguments, and
parameter modes. Builtin and lowered runtime calls use a separate declaration-free marker;
`DeclId::NONE` remains synthetic-test-only and invalid in executable artifacts. Backend
declarations, direct calls, recursion metadata, and tail-call metadata are keyed by `DeclId`.
Only the selected hosted entry retains the exported `main` symbol and ABI. Every other function
symbol is `__ryo_fn_<declaration-index>_<name>`: deterministic within the compilation and
independent of the process-local context number. Compatibility names remain diagnostic labels
and entry-point lookup inputs. Compilation-owned source, declaration, binding, nominal, and
semantic-type identities are complete. Future module and input partitioning remains I-299 work.

Declared Flow places carry their `BindingId`, but `PlaceId` remains distinct storage identity for
temporaries, views, match results, and bindings. Flow publishes a dense `BindingId -> PlaceId` lookup
sized from the current binding table. Construction uses structural lexical scope ancestry rather than
numeric `ScopeId` ordering. `Flow::try_build` reports invalid IDs, declarations, and scope uses as
errors, preventing analysis-ready publication.

`Flow::require_bindings` checks each lookup entry against its place and each binding place against
the lookup. It also validates place name/type metadata, declaration and token-owner provenance, and
the originating body version. The analysis and backend transitions combine this validation with
layout and content-staleness checks, so equal local indices cannot validate a foreign or edited
artifact.

Flow construction records the block only when it needs the builder-supplied final `ReturnVoid`.
`Flow::has_implicit_fallthrough` is true only when that block is reachable. An explicit return is an
exit, not implicit fallthrough; a diverging call, unreachable continuation, or loop backedge also
does not establish a successful exit. After `AnalysisReady` validates the body and before ownership
analysis, `BuiltProgram::analyze` emits `MissingReturn` when the return type is neither `void` nor
the internal error sentinel and the body has reachable implicit fallthrough. Declared errors and
error unions still undergo this check. The diagnostic retains the TIR body span and established
message. A synthetic fall-off in a non-void function traps instead of fabricating a scalar zero
that would violate the return ABI. The source-clean
flag is computed after this check and the ownership diagnostics, and `require_backend_transition`
rejects artifacts when it is false. Sema retains divergence queries used during expression typing,
but final return validation uses this Flow fact rather than another TIR traversal.

Cleanup records its Flow identity. `FunctionSidecar::require_analysis` checks the Flow layout and content before cleanup indexing. It also checks the cleanup seal, exact Flow identity, and all four dense table lengths. Ownership seals each candidate before debug validation so plan resolution accepts the candidate. The validator attaches its summary and seals the candidate again. Analysis publishes the candidate only after these steps succeed. A failed candidate stays local, and previous artifacts remain usable.

Backend preparation checks these associations in every build
and resolves every TIR body and direct user-call ID through the context's declaration table.
Each declaration must match its compatibility name by resolved text. Producer-bound TIR and every
Flow must match the context-owned pool's layout context, and every body span must carry the same
source revision as its declaration. Source-backed declarations must refer to a current source
revision; source-less synthetic declarations have no revision currency to check. Every type reachable
from TIR return types, parameters, bindings, instructions, and nested layouts receives the same
nominal-source and declaration-kind check, including error-set members and union payloads. Nominal
types must also be the declaration's current type revision, preventing retained callers from mixing with rebuilt callees using another
layout. An append-only `TypeId -> DeclId` reverse map preserves provenance for both current and
historical nominal revisions. Every direct callee must have its
body in the backend batch, and duplicate declaration identities are rejected before emission.
Equal compatibility names are valid when their declaration IDs differ. Direct calls to names
dispatched as runtime callees are rejected so validation and emission select the same target. Declaration-free calls must name an executable builtin or
synthesized runtime callee; source-only `assert` and `panic` are excluded. Missing, unknown,
stale, wrong-context, and name-mismatched identities are rejected
before Cranelift. Equal names, arena lengths, or valid local indices do not establish
compatibility. Published artifacts expose immutable references. Content stamps also reject
edits to cloned TIR, Flow, and cleanup arenas, including declaration-only changes. Rebuild an
artifact and its analyses after a representation change.

`CleanupProgram::require_backend_transition` accepts only the compilation context and returns a
`BackendReady` handle that borrows the program and context through emission. The handle resolves
its pool through that same shared borrow, so source replacement or pool mutation cannot occur
after validation. Direct
callers that rely on these declaration guarantees must retain the handle the same way; codegen
does not independently establish declaration identity for arbitrary raw artifacts. Low-level
backend tests intentionally call `Codegen::compile` with raw artifacts to test mechanical emission,
bypassing declaration and source-currency validation rather than exercising publication guarantees.

`SeatAnalysis` tracks path-local generations through homes, displacement, transfers, and joins.
[`CleanupPlan`](../../../ryo-core/src/flow/cleanup.rs) resolves each logical drop into `PlannedRelease` values before emission.
Each planned release records the logical drop index, actual `DropPosition`, resolved `FirePoint`, and `ReleaseStorage`.
`DropOp.binding = Some(place)` requests a current-home release from that exact declaring place.
`None` requests an exact-generation release. This intent covers displaced producers and original parameters.
Unrelated homes are errors. The resolver splits a join into predecessor-edge releases when each edge has one storage choice.
It rejects noncanonical choices instead of selecting storage from active names or register caches.
The backend retains declaring-binding storage after lexical name restoration.
Physical fat-value representations also record their declaring binding, which emission checks before destruction.
Aggregate and payload storage follows the same declaring-binding identities.
Promotion scratch allocations have separate identities for each base-expression site.
They share the ordinary cleanup firing maps and the
[shared resolver](../../../ryo-core/src/flow/fire_points.rs); no promotion sweep reads representation caches.
Flow records call mutations and view bases. RHS aliasing uses resolved reads and parent metadata.

Backend scalar, fat, view, struct, range, and `inout` slot tables use dense `BindingId` indices sized
from the current TIR binding table. Free-target tables carry `BindingId` labels from Flow places in
dense arrays sized from current TIR instruction or parameter metadata. Cleanup resolves releases
through Flow places and binding identities rather than active names. Required join restoration for
scoped slots and range facts remains. Direct backend input validation repeats TIR/Flow binding,
artifact, and direct-call/runtime-dispatch checks before Cranelift emission.

The concrete loop-carried declaration-rank scan is keyed by `BindingId`. The broader ownership-pass
split remains I-287. Complete use sites, statement roots, Flow-only ownership, and generation-aware cleanup are implemented.
I-286 remains open only for the backend migration. Codegen still reads TIR operations and restores lexical slots at joins.

[`LoweredAbi`](../../../ryo-backend/src/codegen/abi.rs) records parameter modes and expansions,
hidden result storage, result convention, target triple, pointer type, and layout context.
Declarations, argument marshalling, callee entry, and return emission consume this description.
Backend preparation rejects incompatible calls before body emission.

Backend caches retain registers, stack addresses, and inline-materialization facts.
They do not choose ownership identities or cleanup positions.
Optional allocation reuse, literal hoisting, range-based guard elision, release elision,
tail calls, and Cranelift optimization can be disabled through the backend test APIs.
Ownership analysis also supplies cleanup without allocation-reuse transfers.

`ryo ir --emit flow` prints existing blocks, steps, terminators, places, source spans,
resolved release storage, transfers, promotion allocations, and validation availability.
The dump uses stage artifacts and the shared resolver. It does not reconstruct execution.

Shared backend literal storage lives in `literals.rs`; scoped lookup lives in `binding_storage.rs`.
Backend preconditions live in `codegen/input.rs`. Frontend ownership transfers live in `transfers.rs`,
aggregate analysis in `aggregates.rs`, cleanup scheduling in `cleanup.rs`,
and materialization diagnostics in `materialization.rs`.

## Why these contracts are required

Structural reachability does not establish execution-path behavior.
An operand walk can discover every instruction without preserving branch
membership, scope, or whether a call actually executes.

The architecture needs four separate contracts:

| Contract | Required information |
|---|---|
| Structural enumeration | Operations, operands, bindings, and projections |
| Control flow | Blocks, successors, backedges, joins, and exits |
| Ownership analysis | Reads, copies, moves, borrows, initialization, and replacement |
| Cleanup lowering | Storage to destroy, its execution path, and its destruction position |

Independent reconstruction of these facts caused missing binding metadata
and incorrect slice-liveness refinement in match expressions.
A common structural visitor alone does not solve those problems.

Earlier audits identified short-circuit, repeated loop-bound, and multi-block elif gaps.
The refreshed builder has conditional logical lowering and records the final elif branch block.
Treat those earlier findings as regression cases, not confirmed defects in the current source.
Validate logical execution, loop preheaders and increments, and multi-block conditions
against the acceptance criteria below before claiming completion.

## Target pipeline

The diagram describes dependencies, not an obligatory sequence of whole-program
passes. Demand-driven queries may request individual bodies or analysis summaries.

```mermaid
flowchart TD
    A[Source to AST to UIR] --> B[Sema: resolution, types, constraints, and patterns]
    B --> C[Typed source TIR]
    B --> Q[Comptime evaluation requested on demand]
    Q --> B
    C --> D[Canonical Flow IR lowering]
    D --> E[Generic ownership, view, capture, and effect analysis]
    E --> F[Abstract cleanup and reference-count obligations]
    F --> G[Generic Flow IR transformations]
    G --> H[Reachable instance collection and monomorphization]
    H --> I[Concrete Flow IR: resolve type and effect obligations]
    I --> J[Inlining and instance optimization]
    J --> K[Cleanup, task, runtime, and ABI lowering]
    I -. discovered callees .-> H
    K -. generated glue and helpers .-> H
    K --> L[Cleanup and ARC optimization]
    L --> V[Final Flow IR and effect verification]
    V --> N[Cranelift IR]
    N --> O[Machine code or objects]
    O --> P[JIT execution or AOT linking]
    B --> R[Reachable native std components and foreign dependencies]
    H --> R
    K --> R
    R --> S[Build or select target-native artifacts]
    S --> P
```

Generic bodies remain typed in terms of parameters and declared constraints.
Ownership can distinguish moves from copies without knowing concrete layout.
Destruction obligations can remain abstract until instance lowering resolves them.
The proposed default shares generic analysis across concrete instances.

Type-dependent comptime generation is an exception to ordinary parametric analysis.
If a compile-time result determines a body's structure, Sema must resolve that
structure before checking the affected body. Cache that work explicitly.
Do not make every generic function use early specialization for this exception.

Transformation ordering must respect analysis validity. A pass that changes
calls, storage, exits, or destruction must preserve the relevant facts or invalidate them.
Recompute the affected analyses before their next consumer.
Validation runs at representation boundaries and after structural transformations.

Sema owns module and name resolution, trait and implementation selection,
pattern validation, and exhaustiveness checks. These responsibilities do not
require additional representations or standalone pipeline stages.

### Mandatory lowering and optional optimization

Separate passes required for correctness from optional optimizations.
Ownership validation, cleanup elaboration, required task/runtime lowering,
concrete layout resolution, and ABI lowering run even when optimizations are disabled.
Required comptime evaluation and generic instantiation also remain enabled.

Inlining, ARC elision, devirtualization, and stack promotion are optional.
Their absence must not change accepted programs or documented observable behavior.
Do not depend on an optimization to remove an invalid operation or repair missing cleanup.
Each optional pass declares its prerequisites and the analyses it preserves or invalidates.
If a proof is unavailable, keep the correct unoptimized operation.

Swift's raw-to-canonical SIL transformations illustrate this separation.
Flow IR phase validators must accept the complete unoptimized route to backend-ready code.

### Comparison with Zig and rustc

| Concern | Zig reference | rustc reference | Ryo target |
|---|---|---|---|
| Semantic analysis | Sema analyzes ZIR and produces AIR; comptime participates in analysis | HIR and typed lowering precede MIR analysis | Sema produces source TIR and requests compile-time results |
| Execution representation | Per-function AIR and explicit liveness analysis | MIR with distinct analysis and runtime phases | Flow IR with explicit phase contracts and ownership dataflow |
| Generic code | Comptime arguments participate in Sema specialization | Generic MIR analysis precedes collection of concrete instances | Shared parametric analysis, then reachable instance expansion |
| Constant evaluation | Integrated with Sema | Dedicated MIR queries for constant evaluation | Demand-driven evaluation artifacts separate from runtime optimization |
| Backend boundary | Backend preparation depends on the selected backend | Concrete instance codegen resolves layout and ABI | Backend-ready Flow IR resolves layout, ABI, cleanup, and runtime operations |

These are architectural comparisons, not equivalent language semantics.
Ryo keeps its specified ownership, destruction, and concurrency rules.
The upstream sources below explain the reference implementations.

## Target representation contracts

### TIR and Flow IR

TIR preserves typed source information for lowering and diagnostics.
Flow IR owns execution. Backend code may consult source metadata, but it must not
walk TIR to reconstruct branches, scopes, or cleanup paths.

Flow IR uses explicit basic blocks and terminators. Result-producing branches
transfer values into a defined join result or destination place.
Diverging paths do not contribute a value to that join.

Logical operators need conditional blocks for their right-hand operands. While conditions execute on
backedges. For bounds and induction initialization execute in the preheader.
The loop test and increment have explicit positions.
Conditions can contain their own control flow.

Block allocation order is not a propagation order. Provide graph traversals
and loop convergence. Do not assume one forward scan computes dataflow facts.

### Flow IR phases and validators

Construction validators check Flow structure in debug builds.
Ownership validators check per-path destruction, view protection, displacement,
and promotion pairing in `ownership/cleanup_validation.rs` and its responsibility-named children.
Their event model uses the same resolved storage that backend emission consumes.
Each promotion allocation has its own discharge group, independent of its borrowed source.
A reseat starts a new generation even when the previous value moved out.

`FunctionSidecar.validation_outcome()` distinguishes unavailable, skipped, incomplete,
and completed checks. Invalid artifact transitions return errors; developer cleanup assertions
reject proven invalid schedules. `proof_complete()` requires all required checks to run
and every not-proved counter to be zero. Source-error gating cannot report a complete proof.
Release builds do not run the expensive developer proof. Their unavailable status remains explicit.
Backend preparation enforces body, representation, layout, position, and ABI contracts in release too.
Debug backend preparation rejects skipped or incomplete cleanup proofs.

Define the following phase boundaries. Phase and specialization are separate:
a body can be generic or concrete independently of its analysis phase.

| Phase | Required contract | Validator rejects |
|---|---|---|
| Built | Explicit execution edges, typed values, places, and source provenance | Invalid references, malformed terminators, missing join inputs, or implicit operand execution |
| Analysis-ready | Ownership transfers, captures, and supported exceptional exits are explicit; symbolic obligations are allowed | Hidden moves, incomplete storage lineage, or exits absent from analysis |
| Cleanup-elaborated | Destruction and join obligations are represented on their required paths; generic drop operations can remain symbolic | Exits that bypass obligations, duplicate destruction, or use after destruction |
| Backend-ready | Concrete types, layouts, calls, ABI, and runtime operations are resolved | Symbolic operations, unresolved callees, abstract drops, or unlowered task operations |

Publish each pass's input phase, output phase, and preserved analyses.
Validate phase transitions and structural transformations. A runtime optimization
must not mutate a cached body used for analysis or constant evaluation.
rustc's MIR phases provide a precedent for defining allowed operations at each boundary.

### Storage and ownership

A place identifies storage independently of the value currently stored there.
Bindings, parameters, temporaries, supported projections, captures, and result
destinations have explicit identities. Names are diagnostic labels.

Represent reads, copies, moves, borrows, initialization, replacement, and
supported payload extraction explicitly. Assignment and `inout` writeback update
storage lineage. Cleanup reads the correct current storage.

Generic operations carry their type and effect obligations.
A `Copy` constraint permits a copy. Otherwise, use the documented move rules.
Do not require concrete layout merely to validate ownership.

Unavailable analysis information is distinct from proven absence.
Missing branch information must preserve a live projection, not remove it.

### Cleanup and backend emission

Ownership establishes validity and destruction obligations.
Cleanup elaboration turns those obligations into operations on executable paths.

Preserve eager destruction for pure-memory values and documented resource lifetimes.
Cover replacements, conditional moves, returns, loop exits, and aggregate joins.
Insert reference-count operations when shared ownership requires them.

Codegen consumes operations and terminators mechanically.
A pending sweep or cached value must not determine ownership validity.
Remove superseded anchor schedules and independent binding-map reconstruction.

### Exceptional exits and cancellation

Distinguish normal return, error propagation, panic, and task cancellation.
For each supported mode, record cleanup edges or an explicit runtime unwind contract.
Calls must declare their normal and exceptional behavior. If a runtime profile
terminates execution for a mode, document that boundary rather than inventing an edge.

No supported exit may bypass a required drop, reference-count release, or scope join.
Join scoped children before destroying parent storage that they borrow.
When a destructor yields during cancellation, retain its continuation and live storage.
Define how cancellation is deferred during cleanup and prevent repeated destruction.
Panic during destruction needs a policy consistent with the specification;
an unspecified policy requires a language-design decision before implementation.
State which behavior applies to each core or hosted runtime profile.

### Concrete layout and ABI lowering

Resolve aggregate size, alignment, field and enum layout, parameter passing,
and return conventions before backend emission. Include hidden result pointers,
`inout` pointers, closure environments, foreign signatures, and runtime layouts.
Call sites and callee declarations must use the same ABI description.

Generic ownership does not require concrete layout. Instance lowering does.
Keep ordinary inlining before ABI lowering so it operates on language-level calls.
If a later pass inlines ABI-lowered bodies, it must preserve that ABI explicitly.
Cranelift provides machine legalization and register allocation; Ryo still owns
the mapping from language storage and calls to backend types and signatures.

### Queries, caching, and invalidation

Use stable declaration and instance identities with explicit dependency tracking.
Query inputs include body contents, generic constraints, implementation selection,
type layouts, comptime inputs, effect summaries, target, runtime profile, and options.
An instance key identifies the request; it does not replace dependency tracking.

Changing a generic body invalidates its instances. Changing an inlined callee
invalidates affected callers. Changing an implementation set can invalidate
resolved calls, effects, and reachable instances. Track any external inputs that
comptime is permitted to read, or reject them under the chosen evaluation contract.

Cache immutable artifacts or explicitly version their phase and analysis results.
After a transformation, preserve proven facts or recompute invalidated analyses
before consumption. Follow the [incremental compilation design](../proposal_incremental_compilation.md)
for persistence and scheduling; this migration does not imply that caching is implemented.

### Package metadata and separate compilation

Define a package artifact contract independently of the local query cache.
A downstream compiler needs more than exported symbol names to check calls,
instantiate generics, or optimize across package boundaries.

| Exported information | Downstream use |
|---|---|
| Public declarations, types, constraints, and implementation identities | Name resolution, type checking, and implementation selection |
| Generic bodies with phase and dependency information | Downstream instantiation and validation of cached analysis |
| Eligible inline bodies and their dependencies | Optional cross-package inlining |
| Ownership, capture, and effect summaries | Call analysis without reconstructing an unavailable body |
| ABI descriptions and native dependency manifests | Compatible declarations, artifacts, and final linking |

Persist stable identities and all referenced types and constants.
Version the format and record compiler compatibility, target, runtime profile,
and options wherever they affect an artifact's meaning.
Reject incompatible artifacts or rebuild from available source.
Never reuse a summary after its recorded dependencies change.

Use the same query interfaces for source-built and imported artifacts.
Imported generic bodies enter instance collection; imported inline bodies remain optional.
Public API visibility does not imply that every body must be exported.
Allow lazy decoding so importing one declaration does not load an entire package.
Go's export data provides a precedent for declarations, generic and inline bodies,
and analysis summaries. This contract needs no additional IR.

## Future features and their placement

### FFI and Rust-backed standard library modules

Foreign function interface (FFI) connects generated Ryo code to separately
compiled Rust or C code. Internal runtime calls use this boundary too.
A pure Ryo module uses the ordinary pipeline and needs no FFI.
Static linkage does not remove the foreign calling contract.

Keep essential execution services in the core runtime: allocation, destruction
support, panic handling, and task scheduling where the runtime profile supports them.
Expose library features through importable Ryo std modules.
Select optional Rust implementations from the reachable module and dependency graph.
Do not include every Rust-backed library in every program.
Specialized third-party integrations remain external packages.

```mermaid
flowchart LR
    A[Importable Ryo std API] --> B[Internal foreign declaration]
    B --> C[C-compatible Rust shim]
    C --> D[Rust crate implementation]
```

The Ryo wrapper defines the public API, ownership behavior, and error translation.
Users of that wrapper do not need foreign declarations at each call site.
User-authored foreign declarations serve direct foreign-library integration.
This structure extends the [std design](../spec_std.md) and [Rust wrapper plan](../spec_std_extensions.md).
Importable modules can use statically linked implementations. Import does not imply dynamic loading.

#### Compiler and memory contracts

| Boundary | Responsibility |
|---|---|
| Sema | Resolve foreign declarations and validate supported types, representations, and calling conventions |
| Ownership and effects | Describe input borrows, ownership transfer, retained storage, callbacks, blocking, and thread affinity |
| Flow IR and cleanup | Represent foreign calls, conversions, and foreign-resource destruction explicitly |
| ABI lowering | Match target layouts, parameter and return conventions, and callback signatures |
| Driver and linking | Select native components, supply dependencies, and resolve symbols for JIT and AOT |

Use C-compatible exported shims rather than Rust ABI calls.
Rust's ABI has no stability guarantee. Keep Rust `String`, `Vec`, and trait objects
inside the Rust component. Exchange defined records, pointer/length pairs, or opaque handles.
Do not assume that a Ryo representation matches a Rust representation.

Specify who owns each buffer or handle, whether a call retains it, and how long
returned borrowed storage remains valid. Each allocation needs a matching destruction
operation from its owning component. Register that operation in Flow IR cleanup.
Callback contracts include environment lifetime, unregistration, calling thread,
and reentrancy. An opaque handle does not by itself establish thread safety.

Translate expected foreign errors into the wrapper's documented error type.
Define whether unexpected Rust panics are caught inside the shim or abort execution.
Do not permit unwinding across a boundary without explicit ABI and cleanup support.
Panic catching cannot recover an aborting panic strategy.
Blocking calls must participate in scheduling and cancellation contracts.
An offloaded call cannot release borrowed storage while the native work still uses it.

Rust compiles its own generic implementations and macros.
Ryo monomorphizes Ryo wrappers. Export concrete shim entry points.
Do not infer foreign-call ownership or effects from a signature alone.
Require an explicit contract or conservatively preserve the affected storage and effects.

#### Native artifacts and dependency selection

Build or select native artifacts before final linking or JIT registration.
Cargo and rustc compile Rust components. The Zig linker does not compile Rust crates.
Cross-compilation needs compatible Rust targets, native dependencies, and target ABI settings.

For static builds, compose selected Rust dependencies through one coordinated
`staticlib` build. Avoid independent archives that duplicate Rust runtime symbols.
Do not pass Rust `rlib` artifacts directly to the foreign linker.
Supply required system libraries and platform linker options explicitly.
The [Rust linkage reference](https://doc.rust-lang.org/reference/linkage.html)
describes these artifact constraints.

Record native dependencies in an emission manifest alongside reachable Ryo instances.
Include component versions, features, target, runtime profile, ABI version, and
build options in artifact dependencies and cache validity.
For JIT, define a host-native loading or registration path and keep loaded code alive
until calls, callbacks, and foreign-resource cleanup finish.

Select components by dependency reachability and use linker removal of unused code
where supported. Verify omitted modules through artifact and size comparisons.
Do not assume an unused import or static archive guarantees zero binary cost.
Core profiles must reject components whose allocation or hosted-runtime needs they cannot support.
No additional IR is required for this integration.

### Comptime

Sema requests compile-time results when they determine types, declarations,
constraints, or selected code. The evaluator returns interned values or diagnostics.

Sema can need a result before it can finish typing another body.
If the evaluator uses Flow IR, request an independently typed evaluator body
on demand. Do not require the requesting body, or the whole runtime pipeline,
to finish first. Track dependencies and diagnose evaluation or typing cycles.
This resolves the apparent Sema-to-Flow-to-Sema dependency in the diagram.

Give evaluator artifacts their own eligibility and validation contract.
They may share lowering with runtime bodies, but must not depend on runtime
inlining, ABI lowering, or optimization that removes evaluation information.
An initial implementation can support a restricted evaluator subset;
its unsupported cases must produce explicit diagnostics.

Define permitted operations, recursion and work limits, target arithmetic and
layout semantics, and evaluator memory lifetime. Convert successful results
into immutable interned constants. References inside those constants must refer
to retained constant storage, never temporary evaluator allocations or host pointers.
Ordinary runtime constant folding remains a separate optimization.
Zig's Sema integration and rustc's separate constant-evaluation MIR queries
are useful precedents for this demand-driven boundary.

### Generics and monomorphization

Check ordinary generic bodies against their declared constraints.
Keep symbolic types and abstract operations in generic Flow IR.
Collect reachable concrete instances with an expanding worklist.

Cache instances by declaration identity, type arguments, and relevant comptime values.
Resolve concrete layouts, calls, drop operations, and effect obligations per instance.
Do not repeat generic ownership analysis unless specialization changes its assumptions.

Start from entry points, exports, and other required roots. Include address-taken
callbacks and dynamic implementations where the language requires them.
Resolving calls and lowering cleanup can discover additional instances:
closure bodies, destructor glue, runtime shims, and functions referenced by statics
or constants. Feed those discoveries back into collection until it reaches a fixed point.

Deduplicate requests by instance identity. Distinguish queued, in-progress,
completed, and failed requests. Ordinary recursive calls reuse an instance;
unbounded type or comptime expansion needs a limit and a diagnostic.
Before emission, every required callee and helper must have a resolved declaration
and an emission plan. One scan before cleanup lowering cannot establish this closure.

The design borrows rustc's generic-analysis boundary without adopting Rust's
lifetime annotations or destruction timing. Generic Flow IR and late monomorphization
are architectural targets. The roadmap still owns their implementation schedule.

### Inlining and optimization

Inlining substitutes a callee into its caller. Monomorphization substitutes
generic arguments into a function instance. Neither operation requires the other.

Permit transformations on generic Flow IR where their proofs are valid.
Use concrete instance information for later inlining and optimization.
Preserve ownership and cleanup contracts, or rerun affected analyses.
Apply growth budgets and measure compile time, allocations, and binary size.

Automatic reference counting (ARC) optimization follows explicit retain/release
insertion. Rebase the existing [ARC design](../spec_arc_optimizer.md) onto Flow IR when implemented.
Its current TIR placement describes the earlier pipeline.

### Escape analysis and allocation placement

Ownership analysis establishes whether storage use is valid.
Escape analysis asks whether storage or a reference can outlive a proposed allocation region.
These analyses have different purposes. Escape analysis does not relax ownership rules.

Add escape analysis as an optional Flow IR optimization after required ownership checks.
Use it to consider stack allocation of temporary buffers, closure environments,
and other eligible allocations. Define placement for each transformation relative
to specialization and inlining, since both can expose more precise call behavior.

Track returns, captures, task transfers, shared storage, and foreign calls that retain inputs.
Use declared call summaries or analyze available bodies.
Unknown callees and foreign retention contracts prevent promotion without another valid proof.
A scoped task's join can bound a lifetime, but suspension still needs valid backing storage.

Promotion must preserve destruction timing, address identity where observable,
and every supported exit. Do not move storage to a stack frame that can end before its users.
After calls, captures, or storage change, invalidate escape results or update them with a proof.
Keep the existing allocation when promotion cannot be proved.
Measure allocation counts, execution time, compile time, and stack usage before claiming a benefit.

### Concurrency and parallelism

Closure lowering constructs explicit environments and capture operations.
Ownership checks task transfers and scoped borrowed captures.
A scoped child's borrowed capture protects its owner until the scope join.

The [concurrency implementation plan](../spec_concurrency.md) proposes inferred yield effects.
Compute function summaries over the call graph, including recursive cycles.
Keep generic summaries parametric and resolve concrete implementations when known.
Include implicit destructor calls. Recheck effects after transformations that change calls.
Proposal-only restrictions still require their language-design approval.

Cleanup must account for cancellation and scope exits before runtime lowering.
The specification permits destructors to yield during cancellation cleanup.
The compiler/runtime contract must preserve live storage and complete required joins.

Native concurrency uses the planned stackful runtime.
A Rust-style async state-machine transformation is not a native requirement.
Task creation, suspension, channels, joins, and cancellation lower through explicit runtime operations.

Parallel collection APIs do not need a specialization per worker or thread.
Worker count is normally a runtime scheduling choice.
Compiler parallelism is separate: query scheduling, intern-pool synchronization,
and analysis ownership inside the compiler.

## Migration steps and acceptance criteria

| Step | Work | Exit condition |
|---|---|---|
| 1. Establish the baseline | Snapshot current behavior, diagnostics, allocations, and affected benchmarks | Reproducible comparisons exist for the PR state and its base |
| 2. Correct execution lowering | Fix short-circuiting, loop initialization/increment, multi-block conditions, and joins; define phases | Flow IR matches observable execution and passes phase validators |
| 3. Establish places and operations | Replace name-based identity and hidden token conventions with explicit storage and transfers | Shadowing, replacement, payloads, and `inout` have complete lineage |
| 4. Migrate ownership and views | Analyze Flow IR blocks and edges, with branch joins and loop convergence | Ownership no longer reconstructs executable control flow from TIR |
| 5. Elaborate cleanup | Materialize destruction and joins on normal and supported exceptional paths | No exit bypasses a live obligation; destruction is not duplicated |
| 6. Migrate codegen | Resolve concrete layout and ABI, then map backend-ready Flow IR to Cranelift | Calls and callees agree; backend control emission and cleanup follow Flow IR exclusively |
| 7. Remove adapters | Delete redundant walkers, schedules, binding reconstruction, and obsolete guards | One authoritative execution model remains |
| 8. Prepare symbolic analysis | Add parameter types, constraints, abstract operations, and parametric effects | Generic bodies can be checked without concrete layouts |
| 9. Add comptime and instances | Implement independent evaluator queries, cycle checks, fixed-point collection, and dependency-aware instance caching | Constants retain valid storage; all required instances and generated helpers are resolved |
| 10. Add transformations | Implement bounded inlining, cleanup optimization, ARC, and eligible allocation promotion | Optional passes preserve semantics; analysis invalidation is correct; performance gates pass |
| 11. Add concurrency integration | Implement captures, task checks, effects, cancellation cleanup, and runtime lowering | Joins protect borrowed storage; yielding cleanup resumes without duplicate destruction |
| 12. Add foreign and native std integration | Implement foreign contracts, optional Rust shims, native manifests, and JIT/AOT dependency resolution | ABI and destruction agree across languages; excluded std components do not become mandatory dependencies |
| 13. Add package artifacts | Export versioned declarations, required bodies, analysis summaries, ABI, and dependency metadata | Source and artifact imports agree; downstream instantiation works; stale or incompatible artifacts are rejected or rebuilt |

Steps 2–7 complete the current architecture migration.
Steps 8–13 extend that architecture for future features.
Symbolic types and explicit effect/cleanup boundaries must remain possible during the earlier steps.
Step 6 validates existing runtime calls. Step 12 extends that boundary to general FFI
and optional native modules. Feature sequencing remains owned by the roadmap.

### Current issue dependencies

The remaining structural work uses small PRs in this dependency order:

1. Compilation-owned source, declaration, binding, nominal, and semantic-type identities are complete.
2. Address I-299's remaining representation boundaries: introduce deeper read-mostly body/pool
   boundaries and add physical UIR or module partitions where incremental contracts require them.
   Borrowed body views, declaration contracts, and body-local call facts are complete. Declaration
   units own per-function Sema signatures, lifecycle, optional inference state, and TIR by `DeclId`.
   `PreparedSema` enforces registration/nominal/signature preparation before body analysis and
   driven analysis before publication. Cleanup artifacts are keyed by `DeclId` and checked for
   complete batches and exact content/Flow identity at publication and raw backend input. TIR order
   still determines output order; parallel execution is a later consumer, not a migration
   requirement.
3. Make Flow self-contained in I-286. Remove redundant expression walkers under I-298 only
   where the executable representation makes them unnecessary.
4. Unify builtin specifications and shared call checking in I-296 before ownership separation;
   the same catalog feeds typed runtime identities in I-289.
5. Separate ownership and cleanup in I-287, including conditional moves and replacements in I-294.
6. Separate semantic types from target layout and ABI in I-293 and I-289.
7. Carry an explicit entry `DeclId` under I-295 and add core-owned backend fixtures and
   structured backend diagnostics under I-302 during backend migration.
8. Introduce execution and task contexts in I-290 and I-201.

I-300 belongs to the future symbolic-analysis phase. I-301 follows verified self-contained
Flow. I-303 remains deferred performance work rather than a prerequisite for these contracts.

Do not remove an unsupported-feature diagnostic until its protected operation works.
A payload result must receive a controlled diagnostic until transfer and destruction are correct.
Representation changes do not authorize new view escapes or partial moves.

Validate the migration with debug and release builds, JIT and AOT execution,
and the Linux address-sanitizer and Valgrind suites.
Cover match placement, nested conditions, short-circuiting, loops, shadowing,
views, payload ownership, and `inout` replacement.
Add supported exceptional-exit cleanup and call/return ABI cases.
For future features, test comptime dependency cycles and constant storage lifetime,
recursive instance expansion, generated helper discovery, and cache invalidation
after body, implementation, target, and option changes.
For native modules, cover buffer and handle destruction, error and panic boundaries,
callback lifetime, retained inputs, blocking calls, and JIT symbol lifetime.
Check target ABI compatibility, missing-symbol diagnostics, and builds with optional modules excluded.
Run required lowering with optional optimizations disabled.
Compare optimized and unoptimized behavior for destruction order and supported exceptional exits.
For escape analysis, cover returned storage, escaping callbacks, scoped tasks,
retained foreign inputs, and invalidation after inlining.
For package artifacts, compare source and artifact imports across a package boundary.
Cover generic instantiation, optional inline bodies, missing summaries, and compatibility rejection.
Change an exported body or effect summary and check downstream invalidation.
Run Miri when runtime changes require it.

Run workspace tests, formatting, Clippy, and the file-length gate.
Compare match-free workloads, increasing arm counts, and large functions.
Use CodSpeed for the performance gate. Do not promise a speedup without measurements.

## Completion definition

The migration is complete when Flow IR defines execution, ownership analyzes Flow IR,
cleanup is explicit, and codegen follows Flow IR.
Phase validators enforce that boundary, including concrete layout and ABI.
Every supported exit satisfies its destruction and join obligations.
These requirements hold with optional optimizations disabled.
TIR remains available for lowering and diagnostics.
A renamed graph beside the old walkers does not satisfy that definition.

Record genuine remaining work through the repository issue helper.
Do not declare completion by moving the core migration into follow-up issues.
Update architecture references after the relevant consumers migrate.

## References

- Spec: [Section 5](../../specification.md#5-memory-management-ownership-lite) (ownership, views, destruction, and shared values).
- Spec: [Section 6](../../specification.md#6-functions--closures) (functions and captures), [Section 8](../../specification.md#8-traits-behavior) (traits).
- Spec: [Section 9](../../specification.md#9-concurrency-model-taskfuturechannel) (tasks, cancellation, and joins).
- Spec: [Section 14](../../specification.md#14-standard-library) (stdlib layering), [Section 4.11](../../specification.md#411-ffi--c-interoperability) and [Section 17](../../specification.md#17-ffi--unsafe) (foreign integration).
- Dev: [Standard library foundation](../spec_std.md), [Rust-backed std extensions](../spec_std_extensions.md), and [official native packages](../spec_official_packages.md).
- Spec amendments: [Memory model](../spec_slicing_and_memory_model.md), especially scoped task borrows and runtime profiles.
- Dev: [Pipeline alignment](pipeline_alignment.md), [pattern matching](../pattern_matching.md), [concurrency](../spec_concurrency.md), [closure representation](../spec_closure_representation.md), [ARC optimizer](../spec_arc_optimizer.md).
- Contributor rules: [Compiler instructions](../guide_llm_instructions.md).
- Milestones and delivery: [Implementation roadmap](../implementation_roadmap.md).
- Dev: [Incremental compilation](../proposal_incremental_compilation.md) for queries, dependency tracking, and cache validity.
- Zig: [AIR](https://github.com/ziglang/zig/blob/master/src/Air.zig) and [liveness](https://github.com/ziglang/zig/blob/master/src/Air/Liveness.zig) for arena-based representation and explicit branch analysis.
- Zig: [Sema](https://github.com/ziglang/zig/blob/master/src/Sema.zig) for integrated comptime evaluation and specialization; [AIR legalization](https://github.com/ziglang/zig/blob/master/src/Air/Legalize.zig) for backend preparation.
- rustc: [MIR](https://rustc-dev-guide.rust-lang.org/mir/index.html), [dataflow](https://rustc-dev-guide.rust-lang.org/mir/dataflow.html), [drop elaboration](https://rustc-dev-guide.rust-lang.org/mir/drop-elaboration.html), and [monomorphization](https://rustc-dev-guide.rust-lang.org/backend/monomorph.html) for analysis boundaries and explicit operations.
- rustc: [MIR phases](https://doc.rust-lang.org/nightly/nightly-rustc/rustc_middle/mir/enum.MirPhase.html) and [MIR passes and queries](https://rustc-dev-guide.rust-lang.org/mir/passes.html) for phase-specific contracts and separate evaluator artifacts.
- rustc: [Constant evaluation](https://rustc-dev-guide.rust-lang.org/const-eval.html), [instance collector](https://doc.rust-lang.org/nightly/nightly-rustc/rustc_monomorphize/collector/index.html), [backend lowering](https://rustc-dev-guide.rust-lang.org/backend/lowering-mir.html), and [incremental queries](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation.html) for evaluation, reachability, ABI, and dependency tracking.
- Rust: [Foreign ABIs](https://doc.rust-lang.org/reference/items/external-blocks.html), [linkage](https://doc.rust-lang.org/reference/linkage.html), and [FFI contracts](https://doc.rust-lang.org/nomicon/ffi.html) for shims, artifacts, callbacks, and unwinding.
- Go: [Compiler architecture and export data](https://go.dev/src/cmd/compile/README) for package artifacts, call summaries, and escape analysis.
- Swift: [Compiler architecture](https://www.swift.org/documentation/swift-compiler/) for mandatory SIL transformations separated from optional specialization and ARC optimization.
