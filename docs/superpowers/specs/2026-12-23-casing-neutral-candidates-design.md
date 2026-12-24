# Casing-Neutral Candidate Resolution (I-297)

**Status:** Approved temporary design artifact. Delete it after the migration is complete and durable documentation matches the code.

## Goal

Remove identifier-case checks from AST and UIR candidate selection without changing accepted programs, diagnostics, recovery, or execution. Resolve functions, variables, methods, enums, errors, and match candidates from declarations and lexical scope instead of ASCII case.

This design covers I-297 in three sequential PRs. It does not authorize a language-specification change.

## Behavior preservation

The migration must preserve:

- accepted and rejected source programs;
- diagnostic codes, messages, spans, ordering, and recovery;
- PascalCase declaration checks and lowercase-construction rejection;
- scope shadowing and nominal fallback precedence;
- `inout`, `move`, and ordinary borrow behavior at calls;
- preparation, body-driving, failure, and publication lifecycle;
- JIT and AOT output.

Current lowercase declaration acceptance remains unchanged, and invalid lowercase constructions remain rejected. Existing lowercase-enum and nominal-struct recovery functions remain the source of their diagnostics. The language specification and landing reference do not change.

## Selected architecture

Reuse the existing candidate representation and semantic fallback machinery. Do not add a second unresolved-name IR or a semantic prepass that rewrites UIR.

### Parser

A bare identifier's case no longer selects an AST node kind. The parser still distinguishes a bare receiver from a computed expression because semantic resolution needs that shape.

- Direct calls become `ErrorConstruct` candidates regardless of case.
- Qualified calls and constructions on bare receivers become `VariantConstruct` candidates regardless of case.
- Bare names use the same candidate path regardless of case.
- Match-pattern candidates follow the same casing-neutral representation.
- `postfix_head_enum` becomes a receiver-shape hint with a name and role that do not mention enums. It carries no case classification.
- Existing declaration-name validation remains separate from candidate selection.

Parser recovery may still diagnose a form that current rules reject. Recovery metadata identifies the already-diagnosed form without selecting a semantic constructor. The metadata travels immutably through AST and UIR and remains distinct from mixed-field recovery.

### AstGen

AstGen lowers each candidate once and preserves its source names, forms, spans, argument order, and recovery metadata. It does not inspect declaration tables or repair case classification.

No new candidate wire family is required. Extend the existing candidate recovery representation where the current wires cannot represent parser-rejected forms. Keep UIR and TIR wire layouts separate and update their fixtures when a layout changes.

### Sema

Existing candidate resolvers choose among enum, error, method, function, variable, and recovery using declaration tables and lexical scope. Case-specific compatibility logic selects only the legacy recovery path; it does not make a currently invalid construction valid.

`resolve_variant` and `resolve_error` remain the owners of qualified and unqualified disambiguation. Existing method recovery handles lowercase enum and nominal-struct cases. Recovery metadata prevents an already-diagnosed candidate from acquiring a new semantic meaning or emitting a duplicate diagnostic.

Sema does not mutate AST nodes, UIR instructions, or earlier call-argument facts during candidate resolution.

## Direct-call-argument context

`FuncCtx.call_arg_refs`, its initialization scan, and `mark_call_arg` are removed.

`SemaExprContext` gains a direct-call-argument flag with these rules:

- Call and method analyzers set the flag only for immediate arguments.
- The flag increments the existing expression depth along with the current context transition.
- Nested expression contexts clear the flag.
- Recovered function candidates use the ordinary call analyzer and therefore receive the same flag.
- `analyze_borrow` reads the flag instead of a body-side table.

Only a direct `&` argument can be eligible for an `inout` parameter. Nested or standalone `&` expressions remain invalid. Argument evaluation order and depth-limit behavior remain unchanged.

This is contextual data, not mutable cross-expression state. It cannot leak between sibling arguments or into an error-payload expression.

## Match patterns

Pattern parsing preserves source forms without using ASCII case to choose semantic categories. Semantic pattern resolution retains current lowercase rejection, unknown-variant handling, binding rules, and qualified-member dispatch.

Pattern recovery must not change a bare lowercase binding rejection into an accepted binding or variant. Qualified error-family and enum-member resolution continues to use resolved declarations rather than spelling alone.

## State and failure review

No new program-level lifecycle is introduced.

- `SemaPreparation` and `PreparedSema` retain their current ownership and transitions.
- Candidate metadata is immutable after AstGen.
- The direct-call-argument flag is copied with `SemaExprContext` and reset for nested expressions.
- A parser-rejected candidate cannot transition into a valid constructor during Sema.
- Semantic failures continue to produce the existing error sentinel and recovery TIR.
- Reentrant or nested candidate analysis cannot inherit a sibling's direct-call-argument permission.
- Existing body-map and wire validation covers any new recovery representation before Sema uses it.

The implementation must add boundary tests for these invalid transitions, not only valid constructor cases.

## Error handling and diagnostics

Public behavior is the acceptance boundary. Preserve exact diagnostics for:

- lowercase declarations and constructions;
- unknown names and members;
- methods on enum and struct names;
- mixed, missing, named, positional, and malformed payloads;
- bare and qualified match patterns;
- shadowed nominal names;
- direct, nested, and recovered-call borrow expressions.

Parser-rejected candidates must not cause extra semantic diagnostics. Semantic recovery must continue to analyze exactly the arguments analyzed today, once each and in the same order.

## Verification

### Focused regression matrix

Cover uppercase and lowercase variants of:

- declarations, direct calls, variable reads, and method calls;
- enum and error construction with positional, named, mixed, and missing payloads;
- qualified paths and bare qualified members;
- valid and invalid match patterns;
- variable shadowing and nominal fallback precedence;
- direct, nested, standalone, and recovered-call borrow expressions.

Assert diagnostic codes, messages, spans, order, and relevant AST/UIR shapes. Include AST/UIR recovery round trips and literal wire fixtures for any changed representation.

Retain the existing uppercase recovered-call borrow test and standalone-borrow negative case. Run the deep-expression differential suites to prove context transitions preserve depth behavior.

### Standard and end-to-end checks

Each PR runs the focused suites and the repository's standard checks:

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
```

The final PR also runs focused release ownership tests and JIT/AOT `examples/hello.ryo`, expecting `Hello, World!` from each mode.

### Performance

Keep distinguishing-token checks before optional grammar alternatives and build shared subparsers once. Do not add eager per-body setup for the removed call-argument table.

Compare parser benchmarks on small and large inputs when the grammar changes. Review CodSpeed on every PR. A double-digit tracked regression requires a fix or an explicit recorded decision supported by evidence.

## PR sequence

1. **Direct-call-argument context**
   - Replace `call_arg_refs` and `mark_call_arg` with contextual analysis.
   - Prove direct and recovered-call borrow behavior before changing candidate parsing.

2. **Casing-neutral expressions**
   - Migrate direct and qualified expression candidates.
   - Add recovery metadata and semantic compatibility fallbacks.
   - Preserve the expression diagnostic matrix and UIR fixtures.

3. **Casing-neutral patterns and durable documentation**
   - Migrate match-pattern candidates.
   - Update `docs/dev/guide_compiler.md` and `docs/dev/architectural_fixes/pipeline_migration.md`.
   - Remove I-297 only after the complete matrix passes.

Each PR must be reviewable and independently verified. Do not combine the parser migration with unrelated Flow, pool, caching, parallelism, or optimization work.

## Out of scope

- Accepting lowercase nominal declarations or constructions that are invalid today.
- Changing diagnostic wording to a new style.
- Adding a unified replacement IR for unresolved names.
- Rewriting the intern pool or introducing caches and concurrent interning.
- Self-contained Flow, ownership separation, and later migration issues.
- Micro-optimizations beyond preserving existing hot-path behavior.

## Completion

I-297 is complete when no parser candidate selection depends on ASCII case, Sema candidate resolution does not mutate upstream artifacts or earlier analysis facts, and the complete behavior matrix passes. Delete this temporary spec and the implementation plan only after durable documentation matches the merged code.
