# Compiler Architecture & Developer Guide

**Status:** Implementation (v0.1)

This guide is for agents and contributors extending the Ryo compiler. Load it when working on compiler internals; the always-on rules live in the root `AGENTS.md`.

### Design Inspiration

- **Views and projections:** Hylo is a reference for bounded access to storage — see [pl_references/hylo.md](pl_references/hylo.md). Ryo keeps its own immutable-view, owner-freeze, last-use, and escape rules. Hylo's mutable projections and yielding subscripts are not adopted by this comparison.
- **Compiler architecture (lexer → parser → UIR → Sema → TIR → Flow → ownership/cleanup → codegen):** takes inspiration from the Zig compiler — see [`/docs/dev/pl_references/zig.md`](pl_references/zig.md). TIR stays Zig AIR-shaped; the Flow IR layer between TIR and codegen (explicit blocks/terminators/places — rustc-MIR-shaped in role, not in name) is Ryo's own addition, documented in [`docs/dev/architectural_fixes/pipeline_migration.md`](architectural_fixes/pipeline_migration.md).
- **Concurrency:** takes inspiration from Go — see [`/docs/dev/pl_references/go.md`](pl_references/go.md).
- **Ownership pass (`ryo-frontend/src/ownership/mod.rs` & `ryo-core/src/ownership.rs`):** takes inspiration from Mojo — see [`/docs/dev/pl_references/mojo.md`](pl_references/mojo.md). Zig has no borrow checker, so it is not a useful reference for move semantics. Mojo's MLIR-based lifetime/ASAP-destruction passes are the closest published precedent for what Ryo's spec commits to (no annotated lifetimes, parameters borrow by default, eager destruction at last use). Sema and the IRs themselves remain Zig-shaped.
- **`shared[T]` refcounting & ARC optimizer (planned; status lives in `docs/dev/implementation_roadmap.md`):** takes inspiration from Swift — see [`/docs/dev/spec_arc_optimizer.md`](spec_arc_optimizer.md). Swift's SIL ARC optimizer (aggressive retain/release elision, stack promotion, copy-on-write for collections) is the model. The performance promise of `shared[T]` in spec 5.6 depends on this pass actually existing and working; without it `shared[T]` benchmarks badly.
- **Comparison reference for Rust:** see [`/docs/dev/pl_references/rust.md`](pl_references/rust.md). Rust's `rustc_borrowck` and `Arc<T>` story is the obvious comparison point for both the ownership pass and `shared[T]`. Diagnostic UX bar is set against Rust's renderer.

### Rust Patterns ([Microsoft Rust Guidelines](https://microsoft.github.io/rust-guidelines/agents/all.txt))

- `// SAFETY:` comment on every `unsafe` block explaining soundness
- `debug_assert!` for internal invariants — zero cost in release builds
- Checked/saturating arithmetic for spans, offsets, indices — no silent overflow
- `PathBuf`/`&Path` for file paths, not `String`/`&str`; short-lived borrows across passes
- FFI: `#[repr(C)]` structs, no `String`/`Vec` across boundaries, safe wrappers for unsafe calls

### Compilation Pipeline

```mermaid
flowchart LR
    A["CompilationContext (sources, revisions, and declarations)"] --> B[Lexer]
    B --> C["Indent Preprocessor"]
    C --> D[Parser]
    D --> E[AstGen]
    E --> F["Unresolved UIR"]
    F --> G["Sema: resolution and typing"]
    G --> H[TIR]
    H --> I["Flow + return validation"]
    I --> J[Ownership]
    J --> K["Cleanup (DropOps)"]
    K --> L[Codegen]
    L --> M[Linker]
    M --> N[Executable]
```

(**Flow** — `ryo-core/src/flow.rs` — is the canonical control-flow graph built once per function body after sema: indexed blocks with explicit terminators, a place table for storage identity, and per-step read/write/view facts. Both consumers drive from it: the **Ownership** pass analyzes Flow blocks/terminators post-sema (see `docs/dev/pl_references/mojo.md` and `ryo-frontend/src/ownership/mod.rs`), its cleanup decisions are explicit `DropOp`s positioned on Flow blocks, and **Codegen** maps Flow blocks to Cranelift blocks and dispatches terminators — neither pass reconstructs control flow from TIR statement lists. The authoritative design and phase contracts live in `docs/dev/architectural_fixes/pipeline_migration.md`; see `docs/dev/pattern_matching.md` for the match representation contracts.)

The middle-end is split into two flat-arena IRs modeled after Zig's ZIR/AIR:

- **UIR** (`ryo-core/src/uir.rs`) — Untyped, unresolved IR. Flat `(tag, data)` instruction stream in a program-wide arena, produced structurally by `astgen.rs` from the AST. Sub-expressions are not nested; they live as their own entries reached via `InstRef` indices. Side arenas include `extra: Vec<u32>` for variable-size payloads, `spans` parallel to instructions, and flat type-expression nodes and child lists indexed by `TypeExprId`. Parameters, returns, variables, and nominal fields retain these unresolved, spanned type expressions. Enum, error, and match candidates retain source names, source forms, and argument order rather than resolved `TypeId`s or declaration indices. AstGen does not declare or define types, resolve names to types, check nominal cycles, or select semantic variant/error/method fallbacks.
- **TIR** (`ryo-core/src/tir.rs`) — Typed IR. Same flat shape as UIR but **one arena per function body**, and every instruction carries its resolved `TypeId`. Produced by `sema.rs` from UIR and consumed by `codegen/`. Per-function arenas make generic/inline duplication a `Tir::clone` away. Each body records its compilation-owned `DeclId`; direct user calls carry the callee ID and a compatibility name, while builtin and lowered runtime calls remain declaration-free.

Expression and match candidate AST construction preserves source names and forms without using ASCII case to select a node kind. Expression candidates carry recovery metadata into UIR; match patterns carry it only in the AST, where it guides the resulting UIR shape. Lowercase nested unqualified names become binding targets, while uppercase nested variants follow the deferred nested-pattern diagnostic and wildcard recovery. Rejected whole-arm lowercase names and lowercase payload forms become wildcards; valid uppercase unqualified variants lower as variants. The UIR match wire and Sema therefore see only the existing variant, anonymous, and wildcard forms. Declaration casing checks and diagnostic casing suggestions remain independent of candidate representation.

`CompilationContext` owns the only `DeclarationTable` and the `InternPool` used by executable compilation. Parsing borrows a source and the pool through one scoped API; high-level Sema receives only the context and uses a declaration-only view alongside the pool. Source revisions retain the same pool and historical types. Sema registers functions, structs, enums, declared errors, and error families in one atomic batch before resolution. Registration keys include declaration kind. Sourced keys add source revision and declaration span; source-less keys add stable UIR identity and per-kind UIR index. Result arrays retain current UIR slots when IDs replay from an earlier batch, so foreign declarations do not destabilize existing identities. Every entry has canonical name bytes. Function replay compares kind, name, and span; signature or body changes alone do not change its fingerprint. Nominal entries additionally have a canonical metadata fingerprint over their layout-affecting declarations, with family member slots rather than per-run error positions. Conflicting nominal metadata for one key rejects the whole batch without consuming IDs. Replaying equal source metadata through another pool is idempotent. Replacing a source revision allocates fresh IDs and retains old declarations for diagnostics, but publication rejects stale artifacts. Sema resolves a `DeclId` to its declaration unit and current body slot instead of indexing bodies by declaration index. `DeclId::NONE` is reserved for synthetic test bodies and is invalid in executable artifacts.

Before declaration registration, Sema validates the current UIR and computes `UirBodyMap` (`ryo-core/src/uir/body_map.rs`). Validation checks every type-expression handle and child range, rejects type-expression cycles, and verifies variable, parameter, return, and nominal-field annotations. The checked iterative instruction traversal then covers every inline and wire-encoded child, rejects malformed references and cross-body sharing, leaves orphan instructions unowned, and permits repeated references within one body. Each reachable instruction receives `BodySlot { body, local }`; each body also has a deterministic dense instruction list. Any invalid type expression or instruction ownership emits an internal diagnostic with no declaration registration or TIR. `FuncCtx` sizes instruction side tables to the current body and indexes them by `local`, never by the program-wide `InstRef`. Borrow eligibility is expression-local context: immediate ordinary and recovered call arguments opt in, and nested expressions clear it. Method and candidate analyzers select the context that matches their source form. Borrow-position validation runs on first analysis and before reusing a cached result at another use. An explicit replay bit marks compiler-driven reuse of already scheduled expressions, preserving one diagnostic per source occurrence while leaving distinct cached uses checked. The iterative walker carries both bits on expression tasks; no body-side call-argument table exists. `UirBody` binds each body view to its source UIR and checks instruction membership before decoding. Body helpers read instructions only through this view. Direct-call graph construction scans exact per-body lists through the prepared UIR/map pair instead of inferring ownership from arena ranges.

`sema/resolution.rs` rejects UIR containing stale nominal declaration sources before declaration registration, resolver state, or layout state and stops before signature resolution, so historical replay cannot displace current types. It then declares nominal shells and defines their fields and layouts with explicit pending/in-progress/defined/failed states keyed by `DeclId`. Resolver side tables map current nominal declaration IDs to dense local slots rather than allocating across the compilation's historical ID range. `InternPool` uses one `DeclId -> TypeId` map for structs, enums, declared errors, and error families; equal names with different declaration IDs therefore have different types and independent layout entries. Family aliases receive declaration-specific `ErrorSet` identities at every arity, while structural sets retain independent canonical identities. Alias and explicit-set compatibility compares canonical members rather than `TypeId` equality, including recursively through anonymous-struct fields. Composite and inferred sets intern immutable family dependency snapshots containing the declaration, exact family `TypeId` revision, and canonical members, preserving distinct snapshots even when different family revisions flatten to the same members or a later revision restores earlier members. Backend validation checks those exact revisions and direct nominal types, rejecting retired or redefined families without invalidating member-specific or purely structural artifacts. `join_compatible` merges dependencies from compatible match arms using an explicit work stack and caches completed type pairs. One family revision is enforced across the whole join, including unchanged nominal fields, so conflicts are rejected and arm order cannot drop family identity or repeat shared-subgraph work. Compatibility and backend ABI comparisons use explicit stacks with visited-pair tracking as well. `inout` error-union arguments retain their original storage rather than value-coercing into temporaries. An append-only `TypeId -> DeclId` reverse map retains provenance for every revision so backend validation can check old artifacts too. Physical layouts may be identical when fields and flags match. Every error-family slot has exactly one explicit declaration claim; membership is never inferred from spelling alone. Error-set match dispatch selects the resolved member `TypeId` rather than the first display-name match. Canonical declaration names remain available for diagnostics. Replaying equal layout metadata returns the current `TypeId`; changed resolved metadata allocates a fresh `TypeId` without mutating the old layout, even when the `DeclId` is unchanged. Old artifacts therefore retain their original field types. A failed pass returns the error sentinel instead of publishing an old layout as its result. The pool may retain the last successful mapping for retained artifacts. Retained artifacts remain publishable only while their required sources and reachable nominal types are current; a later analysis alone does not force a rebuild. A failed run does not roll back definitions already advanced, so an older artifact can still become non-current. Error-family member types are published only after member definition succeeds. Failed family lookups return the error sentinel rather than an empty error set. The compiler-known `Utf8Error` registers and lays out lazily on first resolution. Acyclic nominal dependencies are ordered iteratively so each layout is constructed once per resolution pass; any detected cycle returns to the explicit work-stack resolver, preserving its `InfiniteSize` diagnostics. Resumable declarations retain per-field progress and accumulated failure state, and each cycle is diagnosed at most once per declaration field and dependency. Duplicate nominal fields fail before layout installation and retain source-order diagnostics. Type-expression dependency collection and resolution use explicit stacks, including per-child checks and post-order layout construction, so deep annotations do not consume the Rust call stack. Error-family member owners are indexed once in lexical order for candidate and dependency lookup. Sema then resolves every function signature from UIR type expressions. Programs without inferred unions analyze directly in source order without allocating inference state or scheduler machinery. Inferred programs build the direct named-call graph, reject recursive components containing inferred unions, and use `DeclarationScheduler` to finalize callees before callers without recursive body analysis. Deferred coercions are patched before a declaration is marked resolved, and callers of failed components enter the existing diagnostic-only recovery path. Completed TIR slots are collected in current-UIR source order. `FuncCtx` retains a small pool of body-wide variant-state vectors and clears only the slots each walk used, so iterative analysis does not allocate fresh full-body vectors for every walk.

**Preparation typestate.** `sema/preparation.rs` gives `SemaPreparation` ownership of the whole `&Uir`, its optional `UirBodyMap`, and body `Sema`. Body `Sema` reads annotations through a restricted `UirTypeExprView` and has no whole-UIR or body-map storage. `prepare` consumes `SemaPreparation` and produces `PreparedSema` only after registration/body-map validation, nominal resolution, and signature resolution succeed. `PreparedSema` owns the exact UIR/map pair and constructs checked `UirBody` views for body analysis and graph construction. `drive` runs once and completes body analysis, inferred finalization, unresolved-body handling, and dependent recovery before marking the prepared analysis as driven. `finish` requires driven analysis and consumes it to publish source-ordered TIR, inferred signatures, and buffered warnings. Deref compatibility keeps existing expression helpers and lazy `Utf8Error` behavior unchanged; it does not make the pool read-only. Deeper read-mostly body-context and pool separation remain I-299 work.

**Declaration units.** `sema/declaration.rs` stores source-ordered `DeclarationUnit` values with a private `DeclId` lookup. Each unit owns its current-UIR body locator, source name, span, signature, lifecycle, optional inference state, and optional TIR result. Signatures include parameter types, parameter modes, and return types. Signature installation precedes body entry; `Unresolved -> InProgress -> Resolved` requires a stored result, while failure clears provisional TIR and releases dependents through the existing scheduler. Non-inferred programs leave inference storage unallocated. Body diagnostics follow dependency scheduling, with source-order selection among ready bodies; non-inferred programs analyze directly in source order. Inferred-signature collection and result publication use source-order iteration, and the identity map is never an output-order source. Module tables, physical UIR partitions required by incremental contracts, and deeper read-mostly body/pool separation remain I-299 work.

**Binding identity.** `BindingId` and semantic `ScopeId` (`ryo-core/src/binding.rs`) are dense body-local `u32` handles. Their enclosing body, `DeclId`, and artifact version supply provenance; equal raw values in different bodies are unrelated. Each TIR body owns a `BindingTable` with the binding's name, type, kind, scope, and span. Sema allocates parameter IDs first in declaration order, analyzes an initializer before introducing its binding, mints a fresh ID for shadowing, and reuses the resolved ID for assignment and `inout`. Generated temporaries and pattern, match, and destructure bindings use the same table. TIR variable operations and wire payloads carry IDs; within TIR, names are lookup inputs during resolution and metadata labels afterward.

Declared Flow places carry their `BindingId`, while `PlaceId` remains the distinct index of all storage, including temporaries, views, and match results. A dense `BindingId -> PlaceId` lookup is sized from the body's binding table. `Flow::try_build` resolves IDs through structural lexical-scope ancestry, not numeric `ScopeId` order, and rejects unregistered, duplicate, or out-of-scope bindings. Publication checks the lookup in both directions, validates place metadata and token-owner provenance against TIR, and checks body, layout, and content stamps at analysis and backend boundaries. Backend preparation also traverses every type reachable from TIR and rejects stale nominal source revisions and non-current nominal type revisions, including nested fields and error members.

Flow owns typed operations and `ValueId` operands, while TIR remains source and validation metadata. `Join` records explicit result production and incoming-edge `JoinArg` values. Availability uses dominator-tree intervals and per-block step order, so values can have multiple uses and branch-local producers are rejected on other edges. `Flow::require_available` validates operands, control edges, join sources, read and mutation facts, and semantic type compatibility. `Flow::try_build` runs that check before publication. Transformations clone the verified body and publish only after the same check succeeds; block renumbering rebuilds dependent graph metadata and preserves an explicit propagation order. Ownership executes solely from verified Flow through `check_flow`/`check_flows`: `ValueTable` supplies checked operation views and binding metadata, places supply storage identity, and CFG-derived regions supply construct membership and exit paths without lexical statement dispatch. The TIR-taking ownership entry point only validates the source/body association before using the same Flow-only implementation. Backend still consumes TIR operations, so its source/body boundary rejects a Flow whose execution differs from the original artifact rather than emitting the old TIR. Cleanup `DropOp` targets and positions are `ValueId`s, converted to source references only at the current backend compatibility boundary.

Each value has a complete use-site table. The table records every operand occurrence, terminator use, and join argument, including repeated uses by one consumer. `statement_root` links each value to its enclosing statement. Every successful transform rebuilds these tables with the graph and read/write facts. A failed transform leaves the original tables and verified Flow usable.

`SeatAnalysis` tracks path-local generations through homes, displacement, transfers, and joins. `CleanupPlan` resolves each logical `DropOp` into `PlannedRelease` values. Each planned release keeps the logical drop index, actual `DropPosition`, resolved `FirePoint`, and `ReleaseStorage`. `DropOp.binding = Some(place)` requests the current contents of that exact home. `None` requests the exact target generation, including a displaced producer or an original parameter. Noncanonical storage choices at joins are errors. The resolver emits path-specific edge releases when each edge has one choice.

Backend scalar, fat, view, struct, range, and `inout` slot tables use dense `BindingId` indices sized from the current body's binding metadata. Free-target tables carry `BindingId` labels from Flow places in dense arrays sized from current TIR instruction or parameter metadata. Cleanup resolves releases to Flow places and their binding storage; join restoration remains required for control-flow state. Direct backend input validation repeats binding, artifact, and direct-call/runtime-dispatch checks before Cranelift emission. The concrete loop-carried declaration-rank scan is ID-keyed, but the broader ownership-pass split remains I-287.

Backend declarations, direct calls, recursion SCCs, and tail-call candidates use `DeclId` keys rather than source names. Call ABI validation accepts different error-set `TypeId`s only when canonical members, error-union success types, and anonymous-struct fields recursively guarantee identical runtime layouts; declaration identity and source validation remain strict. The first `main`-labeled body is the hosted entry and alone exports `main`; other function symbols use `__ryo_fn_<declaration-index>_<name>`, with names retained as diagnostic labels. Equal source spellings therefore do not conflate declarations, while repeated body IDs are rejected before emission.

Compilation-owned source, declaration, binding, nominal, and semantic-type identities are complete. `BackendReady` borrows its pool through the shared compilation context, preventing source or pool mutation during emission.

`OwnershipSidecar` stores function cleanup in a private `DeclId`-keyed map. TIR source order determines diagnostic and emission order; map iteration never does. Ownership rejects duplicate declaration publication, while frontend publication and raw backend input require a complete batch and select each artifact by `Tir::decl`. `FunctionSidecar::require_analysis` checks the Flow layout and content before cleanup indexing. It also checks the cleanup seal, exact Flow identity, and all four dense table lengths. Ownership seals each candidate before debug validation. The validator resolves that sealed candidate, attaches its summary, and seals the candidate again. A failed candidate stays local and cannot replace a published artifact. The TIR-backed backend boundary keeps the separate `require_flow(tir, flow)` source check.

Module tables, physical UIR partitions required by incremental contracts, and deeper read-mostly body/pool separation remain I-299 work. I-286 self-contained Flow remains open only for the backend migration: ownership is Flow-only, while codegen still reads TIR operations and restores lexical slots at joins.

Flow records the block that needs the builder-supplied final `ReturnVoid` and reports implicit fallthrough only when that block is reachable. At the frontend boundary, `BuiltProgram::analyze` emits `MissingReturn` when the return type is neither `void` nor the internal error sentinel and the body has that fact, including declared errors and error unions. Explicit returns are exits rather than implicit fallthrough; diverging calls, unreachable continuations, and loop backedges do not create a false successful exit. Literal-`true` loop tests refine only this analysis fact without removing canonical CFG edges needed by codegen. A synthetic fall-off in a non-void function traps instead of fabricating a scalar zero that would violate the return ABI. Sema retains TIR divergence queries needed during expression typing, but no longer performs a final TIR return walk.

**Wire payloads.** Variable-size instruction payloads (arg lists, body statement lists, call modes) are `u32` words in the `extra: Vec<u32>` arena, referenced by `ExtraRange`. Most layouts are one module in `ryo-core/src/uir/wires.rs` / `tir/wires.rs`, owning `encode`, `decode`, and a view struct together; the remaining payload layouts live beside their consumers — `destructure_extra` in `destructure.rs`, `match_extra` in `match_.rs`. UIR and TIR layouts stay deliberately separate because the two IRs genuinely diverge (call modes, type slots, keying, and declaration resolution). UIR's `variant_extra` preserves source names and selectors for enum/error candidates; Sema resolves them and emits TIR's separate resolved `enum_lit_extra` from `ryo-core/src/extra.rs`. Literal fixtures pin the exact words against the encoders: `uir/wire_fixtures.rs` (UIR) and `tir/tests.rs` (TIR).

A declarative macro DSL (one declaration per layout generating all three members) was spike-tested and not adopted at the current ~10 low-churn layouts. Revisit only when at least two of these hold:

- layout count grows past ~15
- a second wire-wide operation beyond traversal appears (clone/remap for instance bodies)
- a serialized versioned format ships (incremental compilation artifacts)

The serialized case wants a schema in the rmeta style, not the in-memory macro.

**Mapping to Zig.** When cross-referencing the Zig compiler source for reference:

| Ryo  | Zig file       | Role |
|------|----------------|------|
| UIR  | `src/Zir.zig`  | Flat, untyped instruction stream emitted by `astgen` from the AST. Input to Sema. |
| TIR  | `src/Air.zig`  | Flat, fully-typed instruction stream emitted by Sema, one per function body. Input to codegen. |

Ryo does not produce or consume Zig's ZIR/AIR — these are upstream design references only.

**Niche-filled refs.** `InstRef` (UIR) and `TirRef` (TIR) wrap `NonZeroU32`, so `Option<InstRef>` / `Option<TirRef>` fit in a single 32-bit slot. Slot 0 of each `instructions` arena is a reserved sentinel that is never emitted — do not hand out `InstRef(0)` / `TirRef(0)`, and do not assume index 0 is a real instruction when iterating.

See `docs/dev/architectural_fixes/pipeline_alignment.md` for what remains of the Zig-alignment plan (pending features, divergence notes, future considerations); the shipped phase plan lives in git history.

**Crate and Module Map** (distributed in workspace packages):

#### 1. Binary Executive Crate (`ryo`)
| File | Role |
|------|------|
| `ryo/src/main.rs` | CLI definition (clap), argument-to-driver conversion, and command dispatch; all compiler and toolchain operations go through `ryo-driver` |
| `ryo/build.rs` | Git version status parsing and JIT/AOT runtime building script |

#### 2. Driver Orchestration Crate (`ryo-driver`)
| File | Role |
|------|------|
| `ryo-driver/src/pipeline/mod.rs` | Public pipeline facade and shared source loading / frontend analysis |
| `ryo-driver/src/pipeline/options.rs` | CLI-independent emission and link options |
| `ryo-driver/src/pipeline/diagnostics.rs` | Diagnostic rendering, finalization, and stable diagnostic-code mapping |
| `ryo-driver/src/pipeline/emit.rs` | Token, AST, UIR, TIR, Flow, and Cranelift IR display |
| `ryo-driver/src/pipeline/inspect.rs` | Lex, parse, and staged IR inspection commands |
| `ryo-driver/src/pipeline/run.rs` / `build.rs` | JIT execution and AOT object generation / linking |
| `ryo-driver/src/toolchain.rs` | Toolchain operations exposed to the CLI without a direct binary-to-backend dependency |

#### 3. Frontend Compilation Crate (`ryo-frontend`)
| File | Role |
|---|---|
| `ryo-frontend/src/lexer.rs` | Logos-based tokenizer; emits interned `Token` stream |
| `ryo-frontend/src/indent.rs` | CPython-style Indent/Dedent token insertion over raw lexer output |
| `ryo-frontend/src/grammar.rs` | Chumsky-based grammar over `Token` (produces AST) |
| `ryo-frontend/src/parse.rs` | Source text → AST + diagnostics: lexing, `parse_with_state`, and the `Rich` → `Diag` conversion; the driver's parse entry point |
| `ryo-frontend/src/astgen.rs` | AST → unresolved UIR structural lowering; preserves type expressions and declaration candidates without semantic resolution |
| `ryo-frontend/src/sema.rs` | Semantic analysis facade: validates body ownership, resolves signatures, schedules bodies, and emits TIR |
| `ryo-frontend/src/sema/resolution.rs` | Sema-owned annotation, nominal declaration/definition, and error-family resolution |
| `ryo-frontend/src/sema/scheduler.rs` | Deterministic nonrecursive inferred-dependency scheduling and dependent release |
| `ryo-frontend/src/pipeline.rs` | BuiltProgram, AnalysisReady, and CleanupProgram transitions; Flow return validation, immutable published bodies, and cleanup |
| `ryo-frontend/src/ownership/mod.rs` | Post-sema, pre-codegen ownership flow analysis |
| `ryo-frontend/src/builtins.rs` | Frontend-only interned builtin names and reserved-name handling |

#### 4. Code Generation and Linking Crate (`ryo-backend`)
| File | Role |
|------|------|
| `ryo-backend/src/codegen/` | BackendReadyBody preparation, shared lowered ABI, and mechanical Flow/cleanup emission for JIT and AOT |
| `ryo-backend/src/linker.rs` | Executable linking via the managed Zig toolchain |
| `ryo-backend/src/toolchain.rs` | Zig toolchain download / version pinning / path resolution |
| `ryo-backend/src/runtime_lib.rs` | Static runtime library extraction and caching |
| `ryo-backend/build.rs` | Compiles `ryo-runtime` on demand and exposes environment paths |

#### 5. Shared Core Crate (`ryo-core`)
| File | Role |
|------|------|
| `ryo-core/src/builtins.rs` | Canonical builtin function and runtime ABI callee registry shared by frontend and backend |
| `ryo-core/src/ast.rs` | Surface-syntax AST: typed arenas (`Vec<Expr>` / `Vec<Stmt>` indexed by `ExprId` / `StmtId`, with `ExprKind` / `StmtKind` payload enums, list side arenas, and inline spans); identifiers/types/strings stored as `StringId` |
| `ryo-core/src/uir.rs` | Unresolved UIR data structures (flat, program-wide instruction arena plus unresolved type-expression side arenas) |
| `ryo-core/src/uir/body_map.rs` | Type-expression and instruction-wire validation, exact instruction ownership, deterministic per-body instruction lists, and dense body-local slots |
| `ryo-core/src/tir.rs` | Resolved typed IR data structures (flat, per-function arena) |
| `ryo-core/src/binding.rs` | Dense body-local `BindingId` and semantic `ScopeId` handles plus per-binding name, type, kind, scope, and span metadata |
| `ryo-core/src/uir/wires.rs` / `tir/wires.rs` | Wire payload layouts: one `encode`/`decode`/view module per variable-size payload, deliberately separate per IR (see "Wire payloads" above) |
| `ryo-core/src/uir/wire_fixtures.rs` | Literal word fixtures pinning each UIR payload layout against its encoder |
| `ryo-core/src/flow.rs` | Canonical control flow per function body: indexed blocks + exhaustive terminators (branch/switch/loop-backedge/return/diverging call), the place table (binding identity never keyed by name), per-step read/write/view facts, and `DropOp` positions — the shared execution-structure + storage-identity model for ownership analysis and codegen |
| `ryo-core/src/flow/cleanup.rs` | Resolve releases to declaring Flow places or displaced produced values |
| `ryo-core/src/ownership.rs` | Ownership sidecars, transfer records, promotion lifetimes, and validation outcomes |
| `ryo-core/src/types.rs` | `InternPool` for types and strings; `TypeId` / `StringId` newtypes |
| `ryo-core/src/compilation.rs` | Compilation context: owns the source database and declaration table with their shared process-unique context identity, an intern pool with separate producer identity, and scoped phase borrows |
| `ryo-core/src/declaration.rs` | Compilation-owned `DeclId` allocation, declaration metadata, idempotent registration, and handle validation |
| `ryo-core/src/source.rs` | Immutable source revisions, `SourceId` handles, current/stale lookup, and source/span validation |
| `ryo-core/src/span.rs` | Byte offsets with explicit source identity or a source-less sentinel; derived spans preserve provenance |
| `ryo-core/src/diag.rs` | Structured diagnostics: `Diag`, `DiagCode`, `DiagSink` |
| `ryo-core/src/errors.rs` | Top-level `CompilerError` enum, including invalid-source internal errors |

#### 6. Standard Runtime Library Crate (`runtime`)
| Path | Role |
|---|---|
| `runtime/src/` | Pure Rust/C implementation of the Ryo memory and core runtime library |

---

Dependencies flow unidirectionally from Frontend/Backend/Driver down to Core. The driver-owned `CompilationContext` outlives the artifacts that reference its sources, declarations, and pool. Its `InternPool` is borrowed through scoped phase APIs so identifiers and string literals stay as `Copy` `StringId` handles instead of owned `String`s, and backend-ready artifacts retain the same shared context through emission. Sema resolves all signatures before its scheduler drives bodies through `Unresolved → InProgress → Resolved/Failed`; recursive inferred components fail before body scheduling, while legal recursion with explicit signatures needs no nested body analysis.

## Adding a New Language Feature

Follow this sequence:

### 1. Add Token (ryo-frontend/src/lexer.rs)
Use Logos attributes on the `Token` enum:
```rust
#[token("keyword")]  // Exact match
Keyword,
#[regex(r"[0-9]+")]  // Regex match
Number(&'a str),
```

### 2. Add AST Enum Variant (ryo-core/src/ast.rs)
The AST is a pair of typed arenas (`exprs` / `stmts`), not a pointer tree:
- Add a variant to `StmtKind` or `ExprKind` with `ExprId` / `StmtId` children (never boxed subtrees)
- Variable-size child lists (arg lists, block bodies) go into the `expr_lists` / `stmt_lists` side arenas behind `ExprList` / `StmtList` ranges; scalar payload structs (`VarDecl`, `FunctionDef`, …) stay inline in the variant
- Add a builder method on `Ast` (pushes the value with its inline span, returns the id)
- Consumers write plain exhaustive `match`es on `expr.kind` / `stmt.kind` — adding a variant makes the compiler flag every site you must update

### 3. Add Parser Rule (ryo-frontend/src/grammar.rs)
Use Chumsky combinators: `just(Token::X)` for exact match, `.then()` for sequence, `.or_not()` for optional, `.repeated()` for repetition. The parser is stateful: the chumsky state is `ParseState` (`extra::Full<_, ParseState, ()>`, entered via `parse_with_state`), a frontend-owned wrapper pairing the `Ast` arenas with the intern pool, so node-producing combinators push through `e.state()` (derefs to `Ast`) and yield `ExprId` / `StmtId` (annotate the closure param as `e: &mut Mx<'a, '_, I>` so `e.state()` type-checks). Use `foldl_with` when folding needs state. `e.span()` yields chumsky's `SimpleSpan`; anything stored into the AST or a `Diag` crosses to core's own plain-data `Span` via `crate::spans::cspan` — `ryo-core` carries no chumsky dependency.
```rust
let my_feature = just(Token::Keyword).ignore_then(expr.clone())
    .map_with(|expr, e: &mut Mx<'a, '_, I>| {
        let span = crate::spans::cspan(e.span());
        e.state().my_feature(expr, span)
    });
```

⚠️ Never call `expression_parser()` inside a statement rule — take the shared parser as a parameter (see "Parser Grammar Construction").

### 4. Add UIR Instruction (ryo-core/src/uir.rs)
UIR is **untyped and unresolved**. Add a tag to the `Inst` tag enum (and a payload in `InstData` if needed). For variable-size payloads (arg lists, body statement lists), encode them into the `extra: Vec<u32>` arena and reference them via `ExtraRange`: reuse an existing `*_extra` module in `ryo-core/src/uir/wires.rs` if the shape fits, otherwise add a module there owning `encode`, `decode`, and the view struct together, plus a literal fixture in `uir/wire_fixtures.rs`. Add a span entry parallel to the instruction. Avoid nesting: each sub-expression is its own `InstRef`. Preserve annotations as `TypeExprId`s and declaration uses as source names/forms. Every new inline or wire-encoded child shape must also extend `uir/body_map.rs`'s checked traversal and its ownership tests.

### 5. Add AstGen Case (ryo-frontend/src/astgen.rs)
In `astgen::generate` (and the per-stmt/per-expr helpers), match the new variant and translate it into UIR instructions, following child ids via `ast.expr(id)` / `ast.stmt(id)` / `ast.stmt_list(range)`. AstGen does *no* type checking or semantic resolution — it flattens the AST into unresolved UIR, copies type-expression graphs, preserves declaration candidates, interns source identifiers via `InternPool`, and emits diagnostics through the `DiagSink` only for structural issues. Do not resolve a type, declare a nominal layout, assign a variant/field index, or choose a semantic call fallback here.
```rust
ast::StmtKind::MyFeature(expr) => {
    let expr_ref = gen_expr(b, ast, *expr);
    let r = b.my_feature(expr_ref, ast.stmt_span(stmt));
    out.push(r);
}
```

### 6. Add Sema Case (ryo-frontend/src/sema.rs) → emits TIR
In `sema::analyze`, type-check the UIR instruction and emit the typed equivalent into the per-function `Tir`. Resolve type expressions and declaration identities through Sema's resolution tables, look up source names in the active scope, and push `Diag` values into the `DiagSink` on type errors (analysis continues — do not bail). Every emitted `TypedInst` carries its resolved `TypeId`. Keep annotation and nominal resolution in `sema/resolution.rs`, and represent inferred-signature dependencies in the exact-body call graph so `DeclarationScheduler` finalizes callees before callers without recursive body analysis.

### 7. Add Codegen (ryo-backend/src/codegen/)
Statement steps dispatch in `emit_step` (`codegen/mod.rs`). Value instructions go through the `eval_inst` family (`eval_inst`, `eval_inst_fat`, `eval_inst_view`, `eval_inst_struct`, `eval_inst_enum`). Flow terminators go through `emit_terminator` (`codegen/control.rs`). Common patterns: `builder.ins().iconst()` for ints, `.f64const()` for floats, `.iadd()`/`.fadd()` for add, `.call()` for calls. Final missing-return validation belongs to the frontend Flow boundary, not Sema or codegen; backend publication receives only source-clean, validated artifacts.

### 8. Run All Tests
```bash
cargo test
```

### 9. Update the Tree-sitter Grammar
Language-grammar changes (new keywords, literals, operators, statement forms) must also land in the editor grammar: the `tree-sitter-ryo` repo (standalone sibling checkout — regenerate the parser, extend `queries/highlights.scm`, add corpus tests). Without this, editor highlighting silently drifts from the language.

### Parser Grammar Construction

Grammar builders like `expression_parser()` construct the full parser graph eagerly on every call (`recursive()` allocates a fresh slot each time). Calling one inside a rule that `program_parser()` instantiates per parse multiplies that fixed cost for every parse of every file. Example: the M10 destructuring rule called it 3× at 2 instantiation sites — 6 full grammar builds per parse (~20% slower parse_snippet); fixed in 8ff1ab7 by building the grammar once in `top_level_statement_parser` and threading it into rules as an `expr: impl Parser<...> + Clone` parameter (`Rc` clones are cheap).

- **Adding a rule:** take the shared expression parser as a parameter; never build your own.
- **Reviewing:** any new `expression_parser()` call site in `grammar.rs` is a red flag.
- **Verifying:** `cargo bench -p ryo-frontend -- parse_snippet` (A/B against the base commit; CodSpeed CI tracks these benches).
- **Hot choices pay for failed alternatives.** In chumsky every failed alternative in a `choice()` costs `Rich`-merging bookkeeping, and the postfix loop ends *every* expression with a failed op — so adding a `.`-led op as a naked alternative to the postfix choice taxed every expression in every program (two enum ops regressed `parse_large` ~10% even in enum-free code; fixed in 2830679 by parsing one shared `.` and choosing among tails). New postfix-shaped syntax enters through the shared `dot_op` discriminator, never as an extra raw alternative. When you factor a shared prefix out of ops, spans contract to the tail — re-stamp them (`PostfixOp::with_span`) or every diagnostic underline shifts.

## Error Handling

Middle-end stages emit structured `Diag` values (see `ryo-core/src/diag.rs`). `astgen::generate` and `sema::analyze` accumulate diagnostics through a `DiagSink` so analysis can continue past the first error; `parse_source` (in `ryo-frontend/src/parse.rs`) shares the same model. `lexer::lex` never fails hard — it recovers so the parser still sees a well-formed token stream — and the parser synchronizes at statement boundaries, yielding a diagnostic plus a partial AST with `Error` placeholder nodes (R10), so one syntax error never suppresses diagnostics for the rest of the file. The only early bail is an indentation failure, where the token stream is empty and parsing would be meaningless. Every diagnostic label carries a `SourceId`; the Ariadne renderer resolves each primary and secondary label through the compilation's source database and converts that revision's byte offsets to character offsets independently. Synthetic source-less diagnostics never borrow a filename, and invalid or foreign source handles produce `CompilerError::InternalError`. All stages converge on the same Ariadne-backed `render_diags` and surface as a single `CompilerError::Diagnostics(Vec<Diag>)`. Other stages still use string-typed `CompilerError` variants: `IoError`, `CodegenError`, `LinkError`, `ToolchainError`, `ExecutionError`.

## Testing

```bash
cargo test                      # All workspace tests
cargo test -p ryo-frontend      # Frontend-specific tests
cargo test -- --nocapture       # Show output
```

**Miri (runtime crate) runs with isolation enabled:** `open`, stdin reads, and process spawning are forbidden (stdout/stderr writes are allowed). Gate test bodies that need them behind `if cfg!(miri) { return; }` — subprocess blocks and temp-file I/O — while leaving the in-process unsafe coverage unconditional. The fd-based `read_line_from` path has no Miri coverage for this reason; ASan/Valgrind and normal runs carry it.

**Run Miri locally before pushing runtime changes** (`cargo +nightly miri test -p ryo-runtime`). Miri is installed on the dev machine, and any change to a runtime function that an existing test calls — especially one adding a libc/foreign call — can break the Miri job in ways `cargo test` cannot see (isolation-forbidden foreign calls fail only under Miri's interpreter).

**Runtime FFI boundary:** Before changing `runtime/src/lib.rs`, preserve or document each exported function's C ABI contract: pointer validity and nullability, length and capacity bounds, ownership and lifetime, and aliasing requirements. Check generated callers when changing a contract. This reminder does not complete I-167; the systematic audit of all exported entry points remains open.

## Binary Inspection

`objdump -d` / `otool -tV` (disassembly), `nm` (symbols), `xxd` (hex dump).

## References

- Spec: [Section 3, Syntax & Grammar](../specification.md) and [Section 5, Memory Management](../specification.md)
- Dev: [architectural_fixes/pipeline_migration.md](architectural_fixes/pipeline_migration.md) — compiler pipeline + Flow IR design: representation contracts, phase boundaries, migration steps (authoritative for the Flow layer)
- Dev: [architectural_fixes/pipeline_alignment.md](architectural_fixes/pipeline_alignment.md) — UIR/TIR pipeline: remaining work (comptime/generics substrate), Zig divergence notes, future considerations
- Dev: [implementation_roadmap.md](implementation_roadmap.md) — feature roadmap
- Dev: [guide_llm_instructions.md](guide_llm_instructions.md) — **normative contributor rules (R1–R21)** for compiler work: data-oriented design, Rust discipline, diagnostics, Cranelift discipline, testing
- Dev: [spec_slicing_and_memory_model.md](spec_slicing_and_memory_model.md) — slicing/views/memory-model decisions (D1–D11); amends the base spec
- Docs: [docs/AGENTS.md](../AGENTS.md) — language design and syntax rules
