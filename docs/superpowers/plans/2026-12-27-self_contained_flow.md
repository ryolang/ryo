# Self-Contained Executable Flow Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. This is a temporary artifact; delete it during closure.

**Goal:** Make Flow the only executable representation used by ownership and code generation, with `ValueId` operands, explicit availability, joins, and verified publication.

**Architecture:** Convert finished TIR into a Flow-owned value arena instead of embedding TIR. Keep TIR for semantic analysis, source validation, ABI declarations, and diagnostics. Land value conversion, availability and joins, ownership migration, and codegen migration as separate PRs.

**Tech Stack:** Rust, existing flat TIR/Flow arenas and wire decoders, Cargo tests, JIT/AOT execution, ASan and Valgrind.

## Global Constraints

- Do not change Ryo syntax, diagnostics, ownership rules, cleanup behavior, runtime ABI, or generated output.
- `ValueId` is distinct from `TirRef`; executable `TirRef` aliases are not allowed after publication.
- `PlaceId` remains storage identity, separate from computed values and `BindingId`.
- Lexical scopes are diagnostics metadata only, never execution or join state.
- A failed build or transformation never publishes a new version and leaves the previous verified body usable.
- Keep I-287 ownership separation, I-293/I-289 ABI work, I-217 inlining, general CFG optimization, and performance-only rewrites out of scope.
- Run standard checks and fresh CodeRabbit review for every PR. Do not merge with a valid in-scope review finding open.

## File Structure

- Create `ryo-core/src/flow/values.rs`: `ValueId`, `ValueTable`, checked TIR conversion, and direct value/view access.
- Create `ryo-core/src/flow/value_tests.rs`: value conversion, availability, joins, and transformation tests.
- Modify `ryo-core/src/tir.rs`: generalize `TirData` and `TypedInst` over their reference handle with default `TirRef`, plus reference mapping.
- Modify `ryo-core/src/tir/wires.rs` and `ryo-core/src/tir/views.rs`: generalize views over the reference handle with default `TirRef`.
- Modify `ryo-core/src/flow.rs`: own `ValueTable`, convert executable handles, verify availability and publication, expose provenance for diagnostics.
- Modify `ryo-core/src/flow/build.rs`: convert executable references and explicit join arguments during lowering.
- Modify `ryo-core/src/flow/version.rs` and `version_tests.rs`: verified transformation builders and rollback coverage.
- Modify `ryo-frontend/src/ownership/`: consume Flow operations and places without TIR execution reads.
- Modify `ryo-backend/src/codegen/`: consume Flow operations and join state without TIR execution reads or lexical restoration.
- Modify `docs/dev/guide_compiler.md` and `docs/dev/architectural_fixes/pipeline_migration.md`: durable contracts and dependency removal.
- Modify `ISSUES.md` through `scripts/issue.py` during closure.

---

### Task 1: Introduce the Flow-owned value arena

**Files:**
- Create: `ryo-core/src/flow/values.rs`
- Create: `ryo-core/src/flow/value_tests.rs`
- Modify: `ryo-core/src/tir.rs`
- Modify: `ryo-core/src/tir/wires.rs`
- Modify: `ryo-core/src/tir/views.rs`
- Modify: `ryo-core/src/flow.rs`

**Interfaces:**
- Consumes: finished `Tir` and its inline/extra operands.
- Produces: `ValueId`, `ValueTable::from_tir`, `ValueTable::inst`, `ValueTable::call_view`, and `Flow::values`.

- [ ] **Step 1: Write failing conversion tests**

Create `flow/value_tests.rs` and register `mod value_tests;` in `flow.rs`. Build one body with `1 + 2` and a borrowed call. Assert that `ValueId` is a different Rust type from `TirRef`, inline operands decode correctly, and call arguments decode without calling `Tir::inst` or `Tir::call_view`.

```rust
#[test]
fn values_decode_inline_and_wire_operands_without_tir() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, one, two, Span::EMPTY);
    let callee = pool.intern_str("callee");
    let call = b.call(
        DeclId::NONE,
        callee,
        &[sum],
        &[ParamMode::Borrow],
        int,
        Span::EMPTY,
    );
    let tir = b.finish(&[call]);

    let flow = Flow::build(&tir, &pool);
    let values = flow.values();
    let sum_id = ValueId::from_tir(sum);
    assert!(matches!(
        values.inst(sum_id).data,
        TirData::<ValueId>::BinOp { lhs, rhs } if lhs == ValueId::from_tir(one) && rhs == ValueId::from_tir(two)
    ));
    let call = values.call_view(ValueId::from_tir(call));
    assert_eq!(call.args.at(0), sum_id);
    assert_eq!(call.modes.at(0), ParamMode::Borrow);
    assert_eq!(values.source(sum_id), sum);
}
```

- [ ] **Step 2: Run the test and verify RED**

Run:

```bash
cargo test -p ryo-core flow::value_tests::values_decode_inline_and_wire_operands_without_tir -- --nocapture
```

Expected: `ValueId`, `ValueTable`, and `Flow::values` do not exist.

- [ ] **Step 3: Implement the distinct value handle and conversion**

In `values.rs`, define:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ValueId(NonZeroU32);

impl ValueId {
    pub fn from_tir(value: TirRef) -> Self {
        Self(NonZeroU32::new(value.raw()).expect("ValueId must be non-zero"))
    }

    pub fn raw(self) -> u32 {
        self.0.get()
    }

    pub fn index(self) -> usize {
        self.raw() as usize
    }

    pub fn source(self) -> TirRef {
        TirRef::from_raw(self.raw())
    }

    pub fn param(index: usize) -> Self {
        Self::from_tir(TirRef::param(index))
    }

    pub fn is_param(self) -> bool {
        self.raw() > u32::MAX / 2
    }

    pub fn as_param_index(self) -> Option<u32> {
        self.is_param().then(|| u32::MAX - self.raw())
    }
}

impl ExtraValue for ValueId {
    fn from_extra(raw: u32) -> Self {
        Self::from_tir(TirRef::from_raw(raw))
    }

    fn try_from_extra(raw: u32) -> Option<Self> {
        NonZeroU32::new(raw).map(Self)
    }

    fn to_extra(self) -> u32 {
        self.raw()
    }
}
```

Generalize `TirData` and `TypedInst` as `TirData<R = TirRef>` and `TypedInst<R = TirRef>`, replacing inline `TirRef` operands with `R`. Add `TirData::map_refs` to map every inline operand. Generalize `CallView<'a, R = TirRef>` so `args` is `ExtraList<'a, R>`, with `R: ExtraValue` on decoding methods. Apply the same default-generic rule to other TIR views as they are needed by later tasks; existing TIR callers keep their current types through the defaults.

Implement `ValueTable` with `source_stamp`, `instructions`, `extra`, `spans`, and direct views:

```rust
pub struct ValueTable {
    source_stamp: u64,
    instructions: Vec<TypedInst<ValueId>>,
    extra: Vec<u32>,
    spans: Vec<Span>,
}

impl ValueTable {
    pub fn from_tir(tir: &Tir) -> Self {
        let instructions = tir
            .instructions
            .iter()
            .map(|inst| TypedInst {
                tag: inst.tag,
                ty: inst.ty,
                data: inst.data.map_refs(ValueId::from_tir),
            })
            .collect();
        Self {
            source_stamp: tir.representation_stamp(),
            instructions,
            extra: tir.extra.clone(),
            spans: tir.spans.clone(),
        }
    }

    pub fn inst(&self, id: ValueId) -> &TypedInst<ValueId> {
        &self.instructions[id.index()]
    }

    pub fn source(&self, id: ValueId) -> TirRef {
        id.source()
    }

    pub fn call_view(&self, id: ValueId) -> CallView<'_, ValueId> {
        let range = match self.inst(id).data {
            TirData::Extra(range) => range,
            _ => unreachable!("Call must carry InstData::Extra"),
        };
        crate::tir::call_extra::decode_value(&self.extra[range.as_range()])
    }
}
```

Store `values: ValueTable` in `Flow` and expose `Flow::values(&self) -> &ValueTable`. Build it once during `Flow::build`/`try_build` from the finished TIR. Preserve existing `Flow::extra` for switch block lists; value payloads use `ValueTable::extra` instead. The value table retains its source stamp, and Flow's content stamp covers the value instructions, payloads, and spans. Validation rejects stale or edited value tables instead of refreshing them from TIR.

- [ ] **Step 4: Run conversion and existing core tests**

Run:

```bash
cargo test -p ryo-core flow::value_tests -- --nocapture
cargo test -p ryo-core flow::tests -- --nocapture
cargo test -p ryo-core tir::tests -- --nocapture
```

Expected: all pass without changing TIR behavior.

- [ ] **Step 5: Commit**

```bash
git add ryo-core/src/flow.rs ryo-core/src/flow/values.rs ryo-core/src/flow/value_tests.rs ryo-core/src/tir.rs ryo-core/src/tir/wires.rs ryo-core/src/tir/views.rs
git commit -m "refactor: add Flow-owned value arena"
```

---

### Task 2: Validate required mutations through owned values

**Files:**
- Modify: `ryo-core/src/flow.rs`
- Modify: `ryo-core/src/flow/value_tests.rs`

**Interfaces:**
- Consumes: `Flow::values` from Task 1.
- Produces: `Flow::require_call_mutations(&self, pool)` using only owned operations after publication.

- [ ] **Step 1: Write the failing independence test**

Build an `inout` call, build Flow, drop TIR, and require mutation validation.

```rust
fn inout_call_fixture() -> (Tir, InternPool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let x = pool.intern_str("x");
    let mut b = TirBuilder::new(main, vec![], pool.void(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let decl = crate::tir::test_bindings::var_decl(&mut b, x, true, int, one, Span::EMPTY);
    let binding = crate::tir::BindingId::from_index(0);
    let arg = b.var(binding, int, Span::EMPTY);
    let callee = pool.intern_str("callee");
    let call = b.call(
        DeclId::NONE,
        callee,
        &[arg],
        &[ParamMode::Inout],
        int,
        Span::EMPTY,
    );
    (b.finish(&[decl, call]), pool)
}

#[test]
fn call_mutations_validate_after_tir_is_dropped() {
    let (tir, pool) = inout_call_fixture();
    let flow = Flow::build(&tir, &pool);
    drop(tir);
    flow.require_call_mutations(&pool).unwrap();
}
```

The fixture must put the argument in `inout` mode and use a real local place so validation succeeds through `ValueTable` alone.

- [ ] **Step 2: Run the test and verify RED**

Run:

```bash
cargo test -p ryo-core flow::value_tests::call_mutations_validate_after_tir_is_dropped -- --nocapture
```

Expected: `require_call_mutations` does not exist or still requires TIR operations.

- [ ] **Step 3: Move operation reads behind Flow-owned views**

Change `validate_call_mutations` to public-within-crate `require_call_mutations`, read tags and `call_view` through `self.values`, and resolve `view_base_place` through `ValueTable` instead of TIR. Keep `require_bindings(tir, pool)` as the source/binding metadata boundary and delegate to `require_call_mutations(pool)` so existing callers retain behavior. Preserve mutation order and error strings.

- [ ] **Step 4: Run focused and full local gates**

Run:

```bash
cargo test -p ryo-core flow::value_tests -- --nocapture
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
git diff --check
```

Expected: all pass. Run `coderabbit review --agent --fresh` and address verified findings before opening the value-arena PR.

- [ ] **Step 5: Commit and open the first PR**

```bash
git add ryo-core/src/flow.rs ryo-core/src/flow/value_tests.rs
git commit -m "refactor: validate calls through Flow values"
git push -u origin feat/i-286-self-contained-flow
gh pr create --title "refactor: add Flow-owned value arena" --fill
```

After the value-arena PR passes CI, CodeRabbit, and CodSpeed, merge it and create the availability worktree from the updated main:

```bash
gh pr merge --squash --delete-branch
repo_root=$(cd "$(git rev-parse --git-common-dir)/.." && pwd)
cd "$repo_root"
git worktree remove .worktrees/feat-i-286-self-contained-flow
git branch -D feat/i-286-self-contained-flow
git fetch origin main
git worktree add .worktrees/feat-i-286-availability -b feat/i-286-availability origin/main
```

---

### Task 3: Add availability, multiple-use values, and verified joins

**Files:**
- Modify: `ryo-core/src/flow.rs`
- Modify: `ryo-core/src/flow/build.rs`
- Modify: `ryo-core/src/flow/values.rs`
- Modify: `ryo-core/src/flow/version.rs`
- Create: `ryo-core/src/flow/availability_tests.rs`
- Modify: `ryo-core/src/flow/version_tests.rs`

**Interfaces:**
- Consumes: `ValueId` and `ValueTable`.
- Produces: `Step.inst: ValueId`, value-carrying terminators and places, `JoinArg { value, source }`, `Flow::require_available`, and verified transformation builders.

- [ ] **Step 1: Write failing availability and join tests**

Cover one value used twice on different blocks, a use before production, an unavailable branch operand, a join with a missing argument, and a join with an incompatible type. Use a transformation to replace a value with `BinOp { lhs: sum, rhs: sum }` and prove multiple use succeeds. Assert the previous verified body remains usable after a failed replacement.

```rust
fn sum_fixture() -> (Flow, InternPool, TirRef, TirRef) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let sum = b.binary(TirTag::IAdd, int, one, two, Span::EMPTY);
    let three = b.int_const(3, int, Span::EMPTY);
    let four = b.int_const(4, int, Span::EMPTY);
    let other = b.binary(TirTag::IAdd, int, three, four, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, other, Span::EMPTY);
    let tir = b.finish(&[sum, ret]);
    let flow = Flow::build(&tir, &pool);
    (flow, pool, sum, other)
}

fn branch_fixture() -> (Flow, InternPool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut b = TirBuilder::new(main, vec![], int, Span::EMPTY);
    let cond = b.bool_const(true, pool.bool_(), Span::EMPTY);
    let one = b.int_const(1, int, Span::EMPTY);
    let two = b.int_const(2, int, Span::EMPTY);
    let branch = b.if_stmt(cond, &[one], &[], Some(&[two]), int, Span::EMPTY);
    let ret = b.unary(TirTag::Return, int, branch, Span::EMPTY);
    let tir = b.finish(&[ret]);
    (Flow::build(&tir, &pool), pool)
}

#[test]
fn multiple_uses_verify_when_value_dominates_use() {
    let (flow, pool, sum, other) = sum_fixture();
    let sum_id = ValueId::from_tir(sum);
    let other_id = ValueId::from_tir(other);
    let updated = flow
        .transform()
        .replace_value(other_id, TirData::BinOp {
            lhs: sum_id,
            rhs: sum_id,
        })
        .finish(&pool)
        .expect("multiple uses are available");
    updated.require_available(&pool).unwrap();
}

#[test]
fn failed_join_keeps_previous_verified_body() {
    let (flow, pool) = branch_fixture();
    let error = flow
        .transform()
        .remove_join_argument(0)
        .finish(&pool)
        .expect_err("missing join argument");
    assert!(error.contains("join argument"));
    flow.require_available(&pool).unwrap();
}
```

Add `renumber_blocks` to the transformation API and cover it explicitly:

```rust
#[test]
fn renumbered_blocks_preserve_availability() {
    let (flow, pool) = branch_fixture();
    let renumbered = flow
        .transform()
        .renumber_blocks(&[2, 0, 1, 3])
        .finish(&pool)
        .expect("block renumbering preserves executable identity");
    renumbered.require_available(&pool).unwrap();
    flow.require_available(&pool).unwrap();
}
```

Task 5 executes the same renumbered body through the backend and compares output with the original.

- [ ] **Step 2: Run the tests and verify RED**

Run:

```bash
cargo test -p ryo-core flow::availability_tests -- --nocapture
```

Expected: executable references still use `TirRef`, joins lack explicit arguments, and single-parent assumptions reject shared values.

- [ ] **Step 3: Convert executable handles and implement availability**

Convert `Step.inst`, value-carrying terminators, place producers, and mutation operands to `ValueId`. Retain `TirRef` only in provenance maps and source-validation APIs. Generalize required views over the handle rather than decoding through TIR. Convert `DropOp` targets with the ownership migration so cleanup construction and validation change at one boundary.

Compute availability from block order and explicit join arguments. A value is available after production in its block and at dominated blocks. A join argument records `{ value: ValueId, source: BlockId }`; verification checks availability on that source edge and compatibility with the joined type. Do not use numeric block IDs as execution order.

Implement `Flow::require_available(&self, pool)` to validate every inline and wire operand, every edge, every projection, every join argument, and exactly one terminator per block. A failed check returns an error without changing the verified body.

- [ ] **Step 4: Implement verified transformations**

`Flow::transform()` creates a new unverified builder from the current verified body. `finish(&pool)` runs `require_available` and returns a new immutable Flow only on success. The pool is required because compatible join arguments can have distinct `TypeId`s. A failed transformation returns the error and leaves `self` unchanged. `replace_value`, `remove_join_argument`, and `renumber_blocks` must also verify resulting facts rather than copying stale metadata.

- [ ] **Step 5: Run availability, transformation, and execution tests**

Run:

```bash
cargo test -p ryo-core flow::availability_tests -- --nocapture
cargo test -p ryo-core flow::version_tests -- --nocapture
cargo test -p ryo-core flow::tests -- --nocapture
CARGO_INCREMENTAL=0 cargo test --workspace
```

Expected: all pass, including multiple use, invalid joins, rollback, and block renumbering. Run standard lint/format gates and fresh CodeRabbit review before opening the availability PR.

- [ ] **Step 6: Commit and open the availability PR**

```bash
git add ryo-core/src/flow.rs ryo-core/src/flow/build.rs ryo-core/src/flow/values.rs ryo-core/src/flow/version.rs ryo-core/src/flow/availability_tests.rs ryo-core/src/flow/version_tests.rs ryo-core/src/tir.rs ryo-core/src/tir/wires.rs ryo-core/src/tir/views.rs
git commit -m "refactor: verify Flow availability and joins"
git push -u origin feat/i-286-availability
gh pr create --title "refactor: verify Flow availability and joins" --fill
```

After the availability PR passes CI, CodeRabbit, and CodSpeed, merge it and create the ownership worktree from the updated main:

```bash
gh pr merge --squash --delete-branch
repo_root=$(cd "$(git rev-parse --git-common-dir)/.." && pwd)
cd "$repo_root"
git worktree remove .worktrees/feat-i-286-availability
git branch -D feat/i-286-availability
git fetch origin main
git worktree add .worktrees/feat-i-286-ownership -b feat/i-286-ownership origin/main
```

---

### Task 4: Migrate ownership to Flow operations and places

**Files:**
- Modify: `ryo-frontend/src/ownership/walk.rs`
- Modify: `ryo-frontend/src/ownership/walk/cascades.rs`
- Modify: `ryo-frontend/src/ownership/match_.rs`
- Modify: `ryo-frontend/src/ownership/loops/mod.rs`
- Modify: `ryo-frontend/src/ownership/loops/jumps.rs`
- Modify: `ryo-frontend/src/ownership/aggregates.rs`
- Modify: `ryo-frontend/src/ownership/views.rs`
- Modify: `ryo-frontend/src/ownership/materialization.rs`
- Modify: `ryo-frontend/src/ownership/cleanup_validation.rs`

**Interfaces:**
- Consumes: `ValueId`, `ValueTable`, explicit joins, and verified availability.
- Produces: ownership analysis and cleanup driven only by Flow operations and places.

- [ ] **Step 1: Add failing ownership-independence tests**

Build Flow and drop the source TIR before running ownership through a new Flow-only entry point. Cover nested loops, short-circuit expressions, match joins, early returns, try propagation, break, continue, views, by-move payloads, and `inout` replacement. Assert the resulting `OwnershipSidecar` matches the existing entry point.

```rust
fn ownership_fixture() -> (Tir, CompilationContext) {
    let src = "fn main():\n\tmut i = 0\n\twhile i < 2:\n\t\ti += 1\n";
    let (diags, _sidecar, tirs, context) = check_src_full(src);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    (tirs.into_iter().next().expect("main body"), context)
}

#[test]
fn ownership_matches_tir_transition_fixture_without_tir_input() {
    let (tir, context) = ownership_fixture();
    let pool = context.pool();
    let flow = Flow::try_build(&tir, pool).unwrap();
    let mut expected_sink = DiagSink::new();
    let expected = check(
        std::slice::from_ref(&tir),
        std::slice::from_ref(&flow),
        pool,
        &mut expected_sink,
    );
    drop(tir);
    let mut actual_sink = DiagSink::new();
    let actual = check_flow(&flow, pool, &mut actual_sink);
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
}
```

- [ ] **Step 2: Run the test and verify RED**

Run:

```bash
cargo test -p ryo-frontend ownership::tests::ownership_matches_tir_transition_fixture_without_tir_input -- --nocapture
```

Expected: ownership requires TIR operation decoding and source-region dispatch.

- [ ] **Step 3: Replace operation reads with Flow views**

Change expression and region dispatch to `Flow::values().inst`, `call_view`, `match_view`, and place projections. Keep `Tir` only for binding metadata, source validation, and diagnostic context. Remove source-region execution dispatch; structured metadata may remain for diagnostics. Preserve all cleanup positions, warning messages, and sidecar identity.

- [ ] **Step 4: Run ownership and full behavior checks**

Run:

```bash
cargo test -p ryo-frontend ownership:: -- --nocapture
cargo test --release -p ryo-frontend ownership::
CARGO_INCREMENTAL=0 cargo test --workspace
./scripts/run_linux_tests.sh
```

Expected: all pass, including ASan and Valgrind. Run standard lint/format gates and fresh CodeRabbit review before opening the ownership PR.

- [ ] **Step 5: Commit and open the ownership PR**

```bash
git add ryo-frontend/src/ownership
git commit -m "refactor: drive ownership from Flow operations"
git push -u origin feat/i-286-ownership
gh pr create --title "refactor: drive ownership from Flow operations" --fill
```

After the ownership PR passes CI, CodeRabbit, and CodSpeed, merge it and create the codegen worktree from the updated main:

```bash
gh pr merge --squash --delete-branch
repo_root=$(cd "$(git rev-parse --git-common-dir)/.." && pwd)
cd "$repo_root"
git worktree remove .worktrees/feat-i-286-ownership
git branch -D feat/i-286-ownership
git fetch origin main
git worktree add .worktrees/feat-i-286-codegen -b feat/i-286-codegen origin/main
```

---

### Task 5: Migrate codegen and close I-286

**Files:**
- Modify: `ryo-backend/src/codegen/control.rs`
- Modify: `ryo-backend/src/codegen/expr/mod.rs`
- Modify: `ryo-backend/src/codegen/expr/walker.rs`
- Modify: `ryo-backend/src/codegen/match_.rs`
- Modify: `ryo-backend/src/codegen/binding_storage.rs`
- Modify: `ryo-backend/src/codegen/frees.rs`
- Modify: `ryo-backend/src/codegen/function_context.rs`
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`
- Modify: `ISSUES.md` through `scripts/issue.py`
- Delete: `docs/superpowers/specs/2026-12-27-self_contained_flow_design.md` and this plan

**Interfaces:**
- Consumes: verified Flow bodies, places, joins, and cleanup sidecars.
- Produces: generated code without TIR execution reads or lexical join restoration, durable documentation, and issue closure.

- [ ] **Step 1: Add failing backend-independence tests**

Prepare `BackendReadyBody`, drop or hide the TIR execution view before body emission, and compare generated CLIF with the current path. Include match joins, short-circuit values, loops, returns, and diverging calls. Assert no backend body evaluator reads `ctx.tir.inst` or restores lexical slots to determine execution.

- [ ] **Step 2: Run the tests and verify RED**

Run:

```bash
cargo test -p ryo-backend codegen::tests::flow_body_emission_does_not_decode_tir -- --nocapture
```

Expected: backend evaluation still decodes TIR operations and restores lexical slot tables at joins.

- [ ] **Step 3: Drive backend evaluation through Flow**

Replace expression evaluation and control dispatch with Flow values, explicit join arguments, and place projections. Keep TIR only in `BackendReady` source validation, ABI declarations, and diagnostics. Remove lexical slot restoration from execution decisions. Preserve Cranelift output and runtime behavior.

- [ ] **Step 4: Run backend, JIT/AOT, and full gates**

Run:

```bash
cargo test -p ryo-backend
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
./scripts/run_linux_tests.sh
cargo build --release
./target/release/ryo run examples/hello.ryo
(cd examples && ../target/release/ryo build hello.ryo && ./hello)
```

Expected: all tests and checks pass; both execution modes print `Hello, World!`. Remove the generated `examples/hello` binary.

- [ ] **Step 5: Audit, document, and close the issue**

Audit `ryo-frontend/src/ownership` and `ryo-backend/src/codegen` for remaining `tir.inst`, `tir.call_view`, and source-region execution dependencies. Remaining TIR use must be limited to source validation, binding metadata, ABI declarations, or diagnostics.

Update the compiler guide and migration document with the value arena, availability, join arguments, and publication lifecycle. Remove I-286 from `ISSUES.md` only after these checks and fresh CodeRabbit review pass. Delete the temporary spec and plan during the same closure commit.

- [ ] **Step 6: Commit and open the closure PR**

```bash
git rm docs/superpowers/specs/2026-12-27-self_contained_flow_design.md docs/superpowers/plans/2026-12-27-self_contained_flow.md
git add ryo-backend/src/codegen docs/dev/guide_compiler.md docs/dev/architectural_fixes/pipeline_migration.md ISSUES.md
git commit -m "refactor: emit code from self-contained Flow"
git push -u origin feat/i-286-codegen
gh pr create --title "refactor: emit code from self-contained Flow" --fill
```

Require GitHub tests, CodeRabbit, and CodSpeed to pass before merge. After merge, remove the worktree and local branch.
