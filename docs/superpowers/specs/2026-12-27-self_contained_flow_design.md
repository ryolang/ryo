# Self-Contained Executable Flow (I-286)

**Status:** Approved temporary design artifact. Delete it after the migration is complete and durable documentation matches the code.

## Goal

Make Flow the only executable representation consumed by ownership and code generation. TIR remains available for semantic analysis, source validation, and inspection, but executable operations, operand identities, storage projections, and control-flow effects cross the Flow boundary explicitly.

This design does not change Ryo syntax, type checking, diagnostics, ownership rules, cleanup behavior, runtime ABI, or generated program output.

## Current structural problem

Flow currently records TIR instruction references and relies on TIR for operation decoding, parameter and binding metadata, match payloads, and call arguments. Ownership also uses structured source regions, while code generation restores lexical slot tables at joins. TIR's single-parent forest prevents multiple uses of a computed value and makes CFG-only transformations insufficient.

Cloning TIR into Flow would make the bytes self-contained but would not remove these dependencies. The migration therefore introduces a distinct value arena and explicit availability rules instead of embedding TIR.

## Architecture

### Flow-owned values

Introduce `ValueId`, a body-local `u32` handle distinct from `TirRef`.

Flow owns:

- typed operations and their `ValueId` operands;
- inline operation data and variable-length `extra` payloads;
- operation types and source spans;
- storage places and projection paths;
- block steps, terminators, and join arguments;
- source provenance that maps values back to their originating `TirRef` for diagnostics and artifact validation.

`Flow::try_build` converts a finished TIR body into this representation. Conversion preserves operation order, types, parameter modes, declaration identities, source spans, and generated-code behavior. Inline operands and wire-encoded references are converted to `ValueId`; they are not left as executable `TirRef` aliases.

Existing `TirData` and view types may be generalized over their reference handle with a default of `TirRef`, allowing TIR to keep its current API while Flow uses the same structural data with `ValueId`. If a view cannot be generalized cleanly, Flow receives its own decoder in the module that owns the relevant wire layout. Do not decode through TIR after publication.

`Step.inst`, terminator operands, place producers, drop targets, and other executable value references become `ValueId`. `TirRef` remains only in source provenance and compatibility checks at the TIR/Flow boundary.

### Storage and projection paths

`PlaceId` remains distinct from `ValueId`: values are computations, while places are storage. Parameters, locals, loop variables, temporaries, views, owner tokens, and match results retain their resolved `BindingId` where one exists.

Field projections name their base place and declaration-order field. A field read or replacement therefore does not need lexical scope restoration to find storage. Place validation checks base identity, field index, field type, and projection compatibility.

### Availability and joins

Availability is a property of a value at a block, not a single parent in an expression forest.

- A value is available at its producing block after its step and at blocks dominated by that point, subject to the block's step order.
- A use must reference an available value with the expected operation type.
- Multiple uses of one value are legal when availability holds.
- Joins carry explicit value arguments on their incoming edges. Each argument must be available on that edge and have a type compatible with the joined value.
- Short-circuit and match results use explicit join arguments rather than recognition from the first TIR step or lexical state.
- The current transformation API supports block renumbering without changing value identity or execution. General edge splitting is a future transformation contract; no supported edge-splitting operation exists yet.

TIR's single-parent restriction is not copied into Flow.

### Consumer graph and statement boundaries

Flow records each stepped operation's enclosing statement root during lowering. Parameters and other virtual values have no statement root. A root remains a root when its value gains more consumers. Statement identity describes cleanup timing and does not restore lexical execution state.

Flow supports every availability-valid consumer graph, including values used by independent statements and values used on disjoint branches. Flow records all use sites for each value:

- stepped operation uses and operand positions;
- terminator uses;
- incoming join-edge arguments, including their source edges.

Duplicate occurrences in one operation remain distinct use sites. Call-argument queries identify both the call and the argument position. Ownership and backend compatibility code must not infer execution facts from one arbitrary consumer.

`FirePoints` uses explicit statement roots rather than consumer counts. Block renumbering preserves statement identity. A transformation that moves steps must preserve or deliberately remap that identity and pass verification.

Every transformation rebuilds consumer edges, instruction locations, step facts, place-write indexes, and other affected derived data. Publication is one transaction:

`Verified V0 -> private edited candidate -> rebuild derived data -> fresh identity and content stamp -> full verification -> publish V1`.

A failure discards the candidate. V0, its metadata, and its cleanup remain usable. Independent candidates may start from the same V0.

### Generation and seat cleanup

Cleanup resolution uses a forward CFG analysis rather than function-wide value/home and last-write maps. Its finite state tracks:

- each place's current generation;
- each generation's possible seats: unseated value storage, one or more places on different paths, displaced, transferred, or uninitialized.

Parameters begin seated in their parameter places. `BeforeStep` observes the old generation. A completed replacement retires the displaced generation and seats the replacement. Mutation preserves generation identity. Joins union states, and loops iterate to a fixed point that includes entry, backedge, break, continue, and zero-iteration paths.

Drop intent is explicit in the existing `DropOp.binding` field:

- `Some(place)` releases the generation currently stored in that home;
- `None` releases the exact target generation.

Ownership scheduling annotates named-home releases from its owner and place facts. The scheduler does not rely on a global redirect heuristic. Temporary releases remain exact-generation releases.

`CleanupPlan` resolves storage at each executable firing point. Different arm points may select different homes. If a block-entry point has predecessor-specific storage, the plan represents per-edge alternatives emitted at the predecessor terminator. Conflicting storage at a later point after intervening join steps is a stale or noncanonical schedule and returns an error.

A moved producer selects its destination only on paths through that write. Sibling destinations coexist at a join. A displaced generation cannot alias its replacement. Original parameters retain their parameter home on paths where they were not moved. Return and loop-exit scheduling uses generations live at that point, so sibling paths cannot change fallthrough cleanup.

Ownership scheduling, cleanup validation, inspection, and the current backend consume the same read-only analysis. Uniform current bodies retain their existing emission path and runtime ABI. Exact-generation releases of displaced producers remain valid when their value storage is retained. Stale schedules, including displaced targets without a live exact generation, return an internal error rather than selecting an arbitrary home.

`CleanupPlan` requires the exact Flow identity, layout context, and sidecar content integrity. Public plan resolution accepts only sealed candidate sidecars. A failed candidate analysis or validation publishes neither a new Flow nor new cleanup.

### Control flow and lexical metadata

Loops lower to ordinary blocks and branches, including explicit preheaders, condition tests, backedges, and exits. Break, continue, return, and synthetic fallthrough edges carry the execution effects required by their paths.

Lexical scopes may remain as diagnostic metadata. They do not select execution order, control-flow targets, storage visibility, or join state.

## Publication and transformation state machine

States and ownership:

1. **Building, unverified:** a mutable builder owns the new body. Invalid operation indices, duplicate bindings, malformed projections, and missing terminators are construction errors where practical.
2. **Verified, immutable:** verification has succeeded. Ownership, backend preparation, and publication may consume the body. Public mutation is unavailable.
3. **Transforming, unverified:** a transformation creates a new builder version from a verified body. The previous verified body remains alive and usable.

Verification checks:

- value and operation indices, operand availability, and operation types;
- place bases, projection fields, and binding identities;
- step ordering and exactly one terminator per block;
- edge targets and join argument availability and compatibility;
- required mutation, view, return, loop-exit, and diverging-call effects.

A failed build or transformation returns an error and does not publish the new version. The previous verified version is unchanged. Reentrant or nested analysis cannot mutate a published body or its verification state.

## Sequential PR boundaries

1. **Value arena and conversion:** add `ValueId`, Flow-owned operations and payloads, provenance mapping, and checked conversion. Preserve existing execution and views while adding direct Flow value/decoder tests.
2. **Availability and joins:** add multiple-use support, availability verification, explicit join arguments, and ordinary loop blocks. Reject unavailable operands and incompatible joins.
3. **Ownership migration:** ownership consumes Flow operations and places without TIR execution reads or source-region dispatch. Preserve cleanup and warning behavior.
4. **Codegen and closure:** codegen consumes Flow without TIR execution reads or lexical join restoration. Add transformation and execution-matrix verification, update durable docs, and remove I-286.

A PR must be reviewable and independently verified. Do not combine ownership separation (I-287), builtin/runtime ABI work, inlining, general CFG optimization, or performance-only rewrites with these boundaries.

The ownership PR implements the corrective design in four buildable commits: DAG metadata and rollback, use-site consumers and firing semantics, path-sensitive storage and scheduling, then stale-schedule hardening. Each commit starts with failing regression coverage. These commits do not change the separate codegen PR boundary.

## Verification

Unit and malformed-input coverage:

- conversion round trips for inline and wire operands;
- multiple uses of one value with valid and invalid availability;
- duplicate operands, independent statement consumers, and stable statement roots;
- unavailable operands, bad value types, invalid places and projections;
- missing, duplicate, and mistyped join arguments;
- duplicate terminators and invalid edge targets;
- failed transformation preserving the previous verified body, consumers, firing points, and cleanup;
- block renumbering preserving execution; add edge-splitting and supported-simplification coverage when those transformations exist;
- shared producers moved to different destinations on disjoint arms;
- per-point and per-edge cleanup storage, accepted exact-generation releases of displaced producers with retained storage, and rejection of stale displaced-target schedules.

End-to-end coverage:

- nested loops, short-circuit expressions, match joins, early returns, try propagation, break, and continue;
- match replacement with a sibling return and a post-join read, executed on every arm in JIT and AOT;
- zero-iteration, backedge, break, continue, return, and multiple-destination cleanup paths;
- shadowing, views, by-move payload ownership, `inout` replacement, and diverging calls;
- debug and release tests, JIT and AOT execution, ASan and Valgrind suites;
- explicit pre-migration sidecar fixtures for cleanup positions and ordering where the current test suite provides them;
- optimized versus unoptimized cleanup behavior where the current test suite provides it.

Before closure, audit ownership and backend code for TIR execution reads. Any remaining TIR use must be limited to source validation, binding metadata, ABI declarations, or diagnostics rather than executable control flow or operation decoding.

## Documentation and issue closure

Update `docs/dev/guide_compiler.md`, `docs/dev/architectural_fixes/pipeline_migration.md`, and relevant Flow API comments to describe the value arena, availability, joins, and publication lifecycle. Remove I-286 only after the complete behavior matrix and review gates pass. Delete this temporary spec and its implementation plan during closure.
