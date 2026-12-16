# Compilation-Owned Semantic Type Storage

**Status:** Design for review; implementation not started

This is a temporary design artifact. Delete it when the compilation-context migration is complete.

## Intent

Finish the identity-owned compilation boundary in I-284 by making `CompilationContext` own the `InternPool` used by executable compilation. Sources, declarations, strings, semantic types, and nominal layout revisions must belong to one compilation lifecycle.

Today the driver creates a context and an unrelated pool independently. Sema accepts both as mutable arguments, and backend preparation accepts the pool separately again. Artifact stamps detect many mismatches, but the ownership contract still permits incompatible inputs to be constructed and requires every boundary to repeat validation.

This change preserves language syntax, type semantics, diagnostics, nominal revision behavior, and JIT/AOT execution.

## Goals

- Construct each high-level `CompilationContext` with its own `InternPool`.
- Use that pool from parsing through semantic analysis, Flow construction, ownership, and backend emission.
- Make the absence of an attached pool unrepresentable in `CompilationContext`.
- Prevent high-level Sema and backend-transition APIs from accepting an independently supplied pool.
- Preserve the existing declaration-registration transaction, nominal pending/in-progress/defined/failed states, and current-source checks.
- Retain old semantic types for diagnostics while accepting only current nominal revisions for executable publication.
- Give I-299 a concrete single-writer boundary for later per-declaration inputs, immutable artifacts, and read-mostly body analysis.
- Close I-284 when this boundary is verified; I-299 owns future module tables and input partitioning.

## Non-goals and anti-goals

- No string-store/type-store split, parallel compilation, per-module UIR, or per-body query cache in this PR.
- No target-dependent layout or ABI changes (I-293 and I-289).
- No module, generic, closure, or other language syntax or semantics.
- No optional/detached pool state, pool-swap operation, compatibility setter, or raw-pointer/self-referential context.
- No global `Rc<RefCell<_>>` pool to evade Rust's borrowing rules.
- No performance-only traversal or caching work (I-303).

## Current structure and change surface

`InternPool` contains string storage, semantic type items and extra payloads, nominal declaration mappings, error-family and union interning, enum fields, and its artifact identity. Type display and anonymous-struct metadata use both strings and types.

`CompilationContext` currently owns only `SourceDb` and `DeclarationTable`. Driver parsing creates `InternPool::new()` separately. Sema stores `&mut InternPool` and `&mut CompilationContext`, while `BackendReady` retains a context and an independently supplied pool. Many low-level lexer, UIR, TIR, Flow, type, and ownership tests intentionally use standalone pools.

The main changes are therefore context construction and borrowing, high-level Sema and backend-transition signatures, driver/test helpers that return a separate pool, and the architecture documentation. Existing low-level IR and type tests remain standalone and do not need artificial contexts.

## Approaches

### Move the whole pool into the context — selected

`CompilationContext` owns the existing combined string/type pool. Scoped APIs expose disjoint borrows needed by parsing and analysis. This establishes one owner without splitting every mixed string/type query.

The tradeoff is broader driver, Sema-helper, and test migration, plus a declaration-only semantic context view. String interning remains coupled to semantic types until I-299 defines the actual independent query consumers.

### Split strings and semantic types first

A separate string store would remain available to parsing while the context owned only semantic types. This could make later parallel queries easier, but it would immediately rewrite mixed string/type operations, anonymous-field metadata, type display, and diagnostic formatting. It adds a second storage abstraction before I-299 establishes its consumers. Deferred.

### Retain an external pool and associate its identity

Recording or checking a pool identity in the context would only strengthen validation of the current two-owner model. It would not establish compilation ownership and is rejected as a compatibility patch.

## Representation and APIs

### Compilation ownership

`CompilationContext` gains a private `pool: InternPool`. `CompilationContext::new` creates the source database, declaration table, and pool together. No detached or missing-pool state exists.

Expose:

- `pool(&self) -> &InternPool` for read-only lowering, display, validation, and backend use.
- `pool_mut(&mut self) -> &mut InternPool` for parsing/AstGen string interning and trusted semantic operations.
- A scoped source-and-pool borrow for parsing. It validates the `SourceId`, then returns the borrowed `Source` and mutable pool from disjoint fields, avoiding a source-text copy and preventing source mutation during the borrow.
- A scoped semantic split returning `&mut InternPool` and a declaration-only semantic context view. The view exposes source/declaration reads and validated declaration-registration operations, not mutable source replacement or unrestricted declaration-table access.

`TypeId` remains a pool-local handle in this PR. Existing representation stamps and enclosing-artifact validation continue to establish pool compatibility; raw handles are not serialized or treated as context-independent identities. Nominal `DeclId` mappings retain their existing context validation.

`InternPool::new` remains for low-level tests and standalone lexical/IR utilities. The executable driver and high-level Sema APIs no longer construct or accept such an independent pool.

### Parsing and AstGen

The lexer, parser, and AstGen keep their existing low-level pool parameters. Drivers obtain the pool through the context rather than constructing one separately. UIR producer stamps therefore bind to the pool retained by the same context that registers its sources and declarations.

### Sema

Public `analyze`, `analyze_buffered`, and `analyze_buffered_report` take `&mut CompilationContext` without a separate pool argument. Internally, `Sema` retains the scoped `&mut InternPool` and declaration-only context view so existing type/string operations do not need a parallel query facade.

Declaration registration delegates through the context-owned pool. Registration validates the UIR producer and names against that pool and validates sources against the context before staging declarations. Existing all-or-nothing commit behavior remains unchanged.

Signature resolution and body analysis continue through the existing unresolved/in-progress/resolved/failed states. A failed declaration cannot publish executable TIR. Type storage may retain diagnostic or failed-resolution internals, but publication still requires source-clean, validated artifacts.

### Flow, ownership, and backend transition

Flow and ownership read the context's pool; their low-level checked APIs can continue accepting `&InternPool` for synthetic tests. High-level drivers do not substitute another pool.

`CleanupProgram::require_backend_transition` takes only `&CompilationContext`. `BackendReady` borrows that context and obtains its pool through the same shared borrow. It cannot retain a pool from another context, and neither source replacement nor pool mutation is possible while the handle is live. Existing body, representation, declaration, nominal-revision, ABI, and cleanup checks remain in force.

Low-level `Codegen::compile` entry points used with raw synthetic artifacts remain mechanical emission APIs; they do not gain publication guarantees.

## State and publication model

- **Initialized:** a context has its source database, declaration table, and pool. Primitive types and well-known strings use existing fixed IDs.
- **Parsing:** only the scoped pool/source borrow is active. No declaration or source revision is mutated.
- **Registration:** declaration staging validates against the context pool and sources. Commit publishes all IDs or rolls back the complete batch; existing capacity-retention behavior is not a semantic publication.
- **Resolution:** nominal shells progress through the existing resolver states. Reentrant cycles and failed dependencies follow current diagnostics and cannot publish executable bodies.
- **Analyzed:** TIR, Flow, and cleanup retain the context pool's representation identity. Partial diagnostic artifacts remain inspectable but cannot enter the backend.
- **Revised source:** replacement keeps the same owned pool and retained type history, allocates fresh declaration identities, and installs new current nominal revisions only after successful layout construction. Old artifacts retain historical type information but fail current-source or nominal-currency publication checks.
- **Backend-ready:** a shared context borrow freezes sources and the pool through emission. Foreign, stale, incomplete, or mismatched artifacts fail before Cranelift.

No new runtime or ownership state machine is introduced. Failed parsing, registration, semantic resolution, ownership, or backend validation follows its existing early-return path without exposing an executable artifact.

## Migration steps

1. Add context-owned pool construction and scoped borrow APIs, with core lifecycle tests.
2. Move driver parsing/AstGen to the owned pool and migrate high-level Sema entry points to the semantic split.
3. Migrate Sema helpers, nominal/declaration tests, benches, and pipeline helpers to retain the context rather than return an independent pool. Leave genuinely low-level pool tests unchanged.
4. Make backend preparation derive its pool from `&CompilationContext`; update drivers and compile-fail borrowing coverage.
5. Add source-revision and wrong-context regression coverage, update current-pipeline documentation, and close I-284 with module/input partitioning explicitly carried by I-299.

These are reviewable commits in one PR, not separately publishable intermediate representations.

## Verification

- A context retains strings, primitive types, nominal types, and declaration identities across parsing and analysis without a second pool.
- Two source revisions in one context reuse the owned pool, receive fresh declaration/nominal identities, retain old revisions for diagnostics, reject the stale executable, and accept the rebuilt current executable.
- Foreign source handles fail the scoped parsing borrow without mutating the pool.
- A pool/UIR/TIR from another context fails existing representation or declaration validation; high-level APIs cannot silently substitute the context's pool for supplied artifacts.
- Registration conflict rollback, failed nominal resolution, recursive signatures, duplicate spellings, and source-less synthetic declarations retain existing behavior.
- `BackendReady` cannot coexist with source replacement or pool mutation; compile-fail coverage reflects the context-owned API.
- Existing JIT/AOT integration tests preserve output, ownership cleanup, inferred errors, and diagnostics.
- Run workspace tests, formatting, Clippy with warnings denied, file-length checks, CodeRabbit review, and CodSpeed gates. Run Linux ASan/Valgrind when ownership-affecting integration coverage requires it.

## Builder decisions

Use `compilation.rs` for context ownership and scoped phase borrows rather than adding a new catch-all module. Keep low-level pool-based IR APIs and fixtures. Test helpers may return `CompilationContext` and borrow its pool, but must not extract the pool from an executable compilation and continue as if it were independent. Exact helper names and the smallest declaration-view surface are implementation choices; the ownership and publication constraints above are not.
