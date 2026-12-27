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
- A transformation may renumber blocks or split edges without changing value identity or execution.

TIR's single-parent restriction is not copied into Flow.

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

## Verification

Unit and malformed-input coverage:

- conversion round trips for inline and wire operands;
- multiple uses of one value with valid and invalid availability;
- unavailable operands, bad value types, invalid places and projections;
- missing, duplicate, and mistyped join arguments;
- duplicate terminators and invalid edge targets;
- failed transformation preserving the previous verified body;
- block renumbering, edge splitting, and supported simplification preserving execution.

End-to-end coverage:

- nested loops, short-circuit expressions, match joins, early returns, try propagation, break, and continue;
- shadowing, views, by-move payload ownership, `inout` replacement, and diverging calls;
- debug and release tests, JIT and AOT execution, ASan and Valgrind suites;
- optimized versus unoptimized cleanup behavior where the current test suite provides it.

Before closure, audit ownership and backend code for TIR execution reads. Any remaining TIR use must be limited to source validation, binding metadata, ABI declarations, or diagnostics rather than executable control flow or operation decoding.

## Documentation and issue closure

Update `docs/dev/guide_compiler.md`, `docs/dev/architectural_fixes/pipeline_migration.md`, and relevant Flow API comments to describe the value arena, availability, joins, and publication lifecycle. Remove I-286 only after the complete behavior matrix and review gates pass. Delete this temporary spec and its implementation plan during closure.
