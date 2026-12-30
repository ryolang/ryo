# Flow DAG Consumers and Path-Sensitive Cleanup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. This is a temporary artifact; delete it during I-286 closure.

**Goal:** Support every availability-valid Flow consumer graph and resolve cleanup from path-local generations instead of global value/home maps.

**Architecture:** Record explicit statement roots and complete use sites, then rebuild all derived metadata transactionally after every transform. Resolve each logical drop into one or more planned releases with actual firing points and path-correct storage, while preserving the existing sidecar and runtime ABI.

**Tech Stack:** Rust, existing Flow/TIR arenas and wire decoders, Cargo tests, JIT/AOT execution, ASan and Valgrind.

## Global Constraints

- Support every availability-valid consumer graph. Do not reject consumer-topology changes merely because the old representation had one parent.
- Do not change Ryo syntax, type checking, diagnostics, ownership rules, runtime ABI, or valid generated output except for confirmed cleanup corrections.
- TIR remains source and binding metadata. Ownership must not read executable operations from TIR or restore lexical execution state.
- `ValueId` identifies values and generations. `PlaceId` identifies storage. Parameters are virtual values and never index instruction arenas.
- `DropOp.binding: Some(place)` always means current-home release. `None` always means exact-generation release.
- A failed build, transformation, cleanup analysis, or validation publishes nothing and leaves the previous verified Flow and cleanup usable.
- Preserve `OwnershipSidecar` declaration identity, diagnostic text and ordering, warning selection, cleanup positions, and drop ordering except where a regression proves the old behavior invalid.
- Backend migration is a later task. Backend edits here only consume the new plan and use-site interfaces while retaining TIR-backed emission and its changed-execution rejection.
- Keep I-287 cleanup-pass separation, I-293/I-289 ABI work, I-217 inlining, general CFG optimization, and performance-only rewrites out of scope.
- Follow test-driven development. Run the required checks and a fresh independent review for each task. Run `coderabbit review --agent --fresh` after the final task and fix every confirmed in-scope finding.

---

### Task 1: Rebuild DAG consumers and statement metadata transactionally

**Files:**
- Create: `ryo-core/src/flow/uses.rs`
- Create: `ryo-core/src/flow/facts.rs`
- Modify: `ryo-core/src/flow.rs`
- Modify: `ryo-core/src/flow/build.rs`
- Modify: `ryo-core/src/flow/transform.rs`
- Modify: `ryo-core/src/flow/availability.rs`
- Test: `ryo-core/src/flow/availability_tests.rs`

**Interfaces:**
- Consumes: existing `Flow`, `ValueTable`, `Step`, `StepFacts`, `Join`, `JoinArg`, and `FlowTransform`.
- Produces: `UseKind`, `UseSite`, `UseTable`, `Flow::uses_of`, `Flow::statement_root`, `Flow::is_statement_root`, and `Flow::rebuild_derived`.

- [ ] **Step 1: Write failing consumer and rollback tests**

Add a third consumer to the existing `sum_fixture` pattern. Transform two independent operations so both consume the same sum, and make one operation consume it twice.

```rust
#[test]
fn uses_include_duplicate_and_independent_consumers_without_moving_roots() {
    let (flow, pool, sum, other, third) = dag_fixture();
    let sum = ValueId::from_tir(sum);
    let other = ValueId::from_tir(other);
    let third = ValueId::from_tir(third);
    let original_root = flow.statement_root(sum);
    let updated = flow
        .transform()
        .replace_value(other, TirData::BinOp { lhs: sum, rhs: sum })
        .replace_value(third, TirData::BinOp { lhs: sum, rhs: other })
        .finish(&pool)
        .expect("available DAG consumers");
    let uses = updated.uses_of(sum);
    assert_eq!(uses.len(), 3);
    assert_eq!(uses.iter().filter(|site| site.user == other).count(), 2);
    assert_eq!(uses.iter().filter(|site| site.user == third).count(), 1);
    assert!(uses.iter().any(|site| site.kind == UseKind::Operand { index: 0 }));
    assert!(uses.iter().any(|site| site.kind == UseKind::Operand { index: 1 }));
    assert_eq!(updated.statement_root(sum), original_root);
    assert!(updated.is_statement_root(sum));
}

#[test]
fn failed_transform_preserves_original_uses_and_statement_roots() {
    let (flow, pool, sum, ..) = dag_fixture();
    let sum = ValueId::from_tir(sum);
    let before_uses = flow.uses_of(sum).to_vec();
    let before_root = flow.statement_root(sum);
    let error = flow
        .transform()
        .replace_value(sum, TirData::BinOp { lhs: sum, rhs: sum })
        .finish(&pool)
        .expect_err("self dependence is unavailable");
    assert!(error.contains("unavailable"), "{error}");
    assert_eq!(flow.uses_of(sum), before_uses);
    assert_eq!(flow.statement_root(sum), before_root);
    flow.require_available(&pool).unwrap();
}
```

Construct `dag_fixture` with `sum = 1 + 2`, `other = 3 + 4`, `third = 5 + 6`, and `return third`, following `sum_fixture` in `availability_tests.rs`. All values must have real statement steps.

- [ ] **Step 2: Run the tests and verify RED**

```bash
cargo test -p ryo-core flow::availability_tests::uses_include_duplicate_and_independent_consumers_without_moving_roots -- --nocapture
cargo test -p ryo-core flow::availability_tests::failed_transform_preserves_original_uses_and_statement_roots -- --nocapture
```

Expected: compilation fails because `UseKind`, `uses_of`, `statement_root`, and `is_statement_root` do not exist.

- [ ] **Step 3: Implement statement roots, use sites, and full derived-data rebuilds**

Create `uses.rs` with these public types and queries. `user` is the consuming operation or join result. Operand indices include duplicate occurrences. Join uses retain their source edge.

```rust
use super::{BlockId, Flow, ValueId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UseKind {
    Operand { index: u32 },
    Terminator,
    JoinArgument { source: BlockId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UseSite {
    pub user: ValueId,
    pub kind: UseKind,
}

#[derive(Clone, Debug, Default)]
pub struct UseTable {
    by_value: Vec<Vec<UseSite>>,
}

impl UseTable {
    pub fn get(&self, value: ValueId) -> &[UseSite] {
        self.by_value.get(value.index()).map_or(&[], Vec::as_slice)
    }
}

impl Flow {
    pub fn uses_of(&self, value: ValueId) -> &[UseSite] {
        self.uses.get(value)
    }

    pub fn statement_root(&self, value: ValueId) -> Option<ValueId> {
        self.inst_meta.get(value.index())?.statement.map(ValueId::from_raw)
    }

    pub fn is_statement_root(&self, value: ValueId) -> bool {
        self.statement_root(value) == Some(value)
    }
}
```

Export `UseKind`, `UseSite`, and `UseTable` from `flow.rs`. Replace `InstMeta.parent` with `statement: Option<u32>`. Add `current_statement: Option<TirRef>` to the builder. Set it in `emit_stmt`, restore the previous value after nested statements, and stamp every emitted instruction with its enclosing statement. Parameters and virtual values retain `None`. Do not infer roots from consumer counts.

Create `facts.rs` to derive `StepFacts` and place-write indexes from Flow operations and resolved places. Move the builder's TIR-independent fact logic into this module. Use the same implementation for initial Flow construction and later rebuilds.

Implement `rebuild_derived` to reconstruct CFG edges, instruction locations, use sites, step facts, and place-write indexes from canonical operations, steps, terminators, joins, and places.

```rust
impl Flow {
    pub(crate) fn rebuild_derived(&mut self) -> Result<(), String> {
        refresh_graph(self)?;
        self.uses = self.build_use_table()?;
        self.rebuild_step_facts()?;
        self.rebuild_place_writes()?;
        Ok(())
    }
}
```

Call `rebuild_derived` after every `FlowTransform` edit before stamping and `require_available`. Remove the conditional that rebuilds only when `graph_dirty` is true. Keep all edits on the private clone and preserve the original verified value on every error.

- [ ] **Step 4: Run focused and existing Flow tests**

```bash
cargo test -p ryo-core flow::availability_tests::uses_include_duplicate_and_independent_consumers_without_moving_roots -- --nocapture
cargo test -p ryo-core flow::availability_tests::failed_transform_preserves_original_uses_and_statement_roots -- --nocapture
cargo test -p ryo-core flow::availability_tests:: -- --nocapture
cargo test -p ryo-core flow::tests:: -- --nocapture
```

Expected: all pass. Original TIR-derived Flow has the same step facts, statement boundaries, and cleanup behavior as before.

- [ ] **Step 5: Commit**

```bash
git add ryo-core/src/flow.rs ryo-core/src/flow/build.rs ryo-core/src/flow/transform.rs ryo-core/src/flow/availability.rs ryo-core/src/flow/uses.rs ryo-core/src/flow/facts.rs ryo-core/src/flow/availability_tests.rs
git commit -m "refactor: rebuild DAG consumers after Flow transforms"
```

---

### Task 2: Drive firing and ancestry from use sites and statement roots

**Files:**
- Modify: `ryo-core/src/flow/fire_points.rs`
- Modify: `ryo-core/src/flow/inspect.rs`
- Modify: `ryo-frontend/src/ownership/regions.rs`
- Modify: `ryo-frontend/src/ownership/cleanup.rs`
- Modify: `ryo-frontend/src/ownership/walk.rs`
- Modify: `ryo-frontend/src/ownership/loops/jumps.rs`
- Modify: `ryo-frontend/src/ownership/tests/flow_independence.rs`
- Modify: `ryo-frontend/src/sema/tests_errors.rs`
- Modify: `ryo-backend/src/codegen/frees.rs`
- Modify: `ryo-backend/src/codegen/errors.rs`

**Interfaces:**
- Consumes: `UseSite`, `UseKind`, `Flow::uses_of`, `Flow::statement_root`, and `Flow::is_statement_root` from Task 1.
- Produces: execution consumers with no `Flow::parent_of` dependency and stable pre-migration firing/drop order.

- [ ] **Step 1: Add failing firing, specific-use, and ordering regressions**

Test that a shared value keeps its original statement boundary, that a union coercion is borrow-only only at its actual borrow-call argument, and that nested-loop drop order matches an explicit pre-migration fixture.

```rust
#[test]
fn after_shared_value_fires_at_its_original_statement_boundary() {
    let (flow, pool, sum, other, third) = dag_fixture();
    let sum = ValueId::from_tir(sum);
    let other = ValueId::from_tir(other);
    let third = ValueId::from_tir(third);
    let updated = flow
        .transform()
        .replace_value(other, TirData::BinOp { lhs: sum, rhs: sum })
        .replace_value(third, TirData::BinOp { lhs: sum, rhs: other })
        .finish(&pool)
        .unwrap();
    let points = ryo_core::flow::fire_points::FirePoints::new(&updated);
    let ryo_core::flow::fire_points::AfterStepFire::StatementBoundary(point) =
        points.resolve_after_step(sum)
    else {
        panic!("shared value lost its statement boundary");
    };
    let root = updated.block_steps(point.block)[point.ordinal as usize - 1].inst;
    assert_eq!(root, sum);
}
```

For the union test, use one `ErrorUnionCoerce` value in a borrow call and a move call. Assert that `borrow_only_union_coercion` follows only the use site whose `user` is the borrow call and whose operand index contains the coercion. Do not accept a borrow found at another consumer.

For the ordering fixture, record the exact drop positions and targets from pre-migration `d5e6e52` for one nested loop containing an inner `break` followed by an outer `break`. Assert that exact sequence rather than comparing two calls into the new engine.

- [ ] **Step 2: Run the tests and verify RED**

```bash
cargo test -p ryo-core flow::availability_tests::after_shared_value_fires_at_its_original_statement_boundary -- --nocapture
cargo test -p ryo-frontend ownership::tests::flow_independence::nested_loop_drop_order_matches_source_contract -- --nocapture
```

Expected: firing uses stale parent metadata or old single-consumer ordering; nested-loop order differs from the recorded source contract.

- [ ] **Step 3: Migrate every parent-of execution caller**

Use explicit roots for firing and statement ancestry.

```rust
let root = flow.is_statement_root(step.inst);
let root_index = roots[pos as usize..]
    .iter()
    .position(|root| *root)
    .map(|offset| pos as usize + offset);
```

Replace assignment-ancestor chains with statement identity:

```rust
fn has_assignment_ancestor(&self, value: ValueId) -> bool {
    self.flow.statement_root(value).is_some_and(|root| {
        self.tag(root) == TirTag::Assign
    })
}
```

Use `is_statement_root` for `following_assignments` and `last_body_value`. Replace `find_consumers` with a `HashMap<ValueId, Vec<ValueId>>` built from every `UseSite`, retaining duplicate occurrences where behavior depends on them.

For union coercion, match the specific call-argument use:

```rust
let borrow_use = flow.uses_of(coercion).iter().any(|site| {
    site.user == call_id
        && matches!(
            site.kind,
            UseKind::Operand { index }
                if call_view.args.at(index as usize) == coercion
                    && call_view.modes.get(index as usize) == Some(ParamMode::Borrow)
        )
});
```

In backend assignment-alias collection, traverse all use sites with a visited set and mark only assignments whose write place equals the step's read place. Preserve the TIR-backed execution boundary. Update the Sema test helper to inspect all use sites.

Remove `InstMeta.parent` and `Flow::parent_of` after all production callers are migrated. Restore source-order nested-loop scheduling where the explicit fixture proves the CFG traversal changed publication order.

- [ ] **Step 4: Run firing, ownership, backend, and ordering tests**

```bash
cargo test -p ryo-core flow::availability_tests::after_shared_value_fires_at_its_original_statement_boundary -- --nocapture
cargo test -p ryo-frontend ownership::tests::flow_independence:: -- --nocapture
cargo test -p ryo-frontend ownership:: -- --nocapture
cargo test -p ryo-backend
```

Expected: all pass, including the exact nested-loop sequence and existing JIT/AOT backend tests.

- [ ] **Step 5: Commit**

```bash
git add ryo-core/src/flow/fire_points.rs ryo-core/src/flow/inspect.rs ryo-frontend/src/ownership ryo-frontend/src/sema/tests_errors.rs ryo-backend/src/codegen/frees.rs ryo-backend/src/codegen/errors.rs
git commit -m "refactor: consume Flow use sites and statement roots"
```

---

### Task 3: Resolve cleanup from path-local generations and seats

**Files:**
- Create: `ryo-core/src/flow/seats.rs`
- Modify: `ryo-core/src/flow.rs`
- Modify: `ryo-core/src/flow/cleanup.rs`
- Modify: `ryo-core/src/flow/inspect.rs`
- Modify: `ryo-frontend/src/ownership/cleanup.rs`
- Modify: `ryo-frontend/src/ownership/exit_frees.rs`
- Modify: `ryo-frontend/src/ownership/loops/jumps.rs`
- Modify: `ryo-frontend/src/ownership/cleanup_validation/events.rs`
- Modify: `ryo-frontend/src/ownership/tests/match_.rs`
- Modify: `ryo-frontend/src/ownership/tests/flow_independence.rs`
- Modify: `ryo-backend/src/codegen/mod.rs`
- Modify: `ryo-backend/src/codegen/frees.rs`
- Modify: `ryo-backend/src/codegen/function_context.rs`
- Modify: `ryo-backend/tests/binding_identity.rs`
- Modify: `ryo/tests/integration_match.rs`

**Interfaces:**
- Consumes: verified Flow, explicit statement roots, `FunctionSidecar`, `StorageTransfer`, `FirePoint`, and `DropOp` release intent.
- Produces: `SeatAnalysis`, `PlannedRelease`, and `CleanupPlan::releases_for`.

```rust
pub struct PlannedRelease {
    pub drop: usize,
    pub position: DropPosition,
    pub point: FirePoint,
    pub storage: ReleaseStorage,
}

impl CleanupPlan {
    pub fn releases_for(&self, drop: usize) -> impl Iterator<Item = &PlannedRelease> {
        self.releases.iter().filter(move |release| release.drop == drop)
    }
}
```

- [ ] **Step 1: Add the source-valid double-free and shared-destination regressions**

Add this Ryo fixture and assert that `finish(false)` prints nothing while `finish(true)` prints the replacement string twice, plus successful debug cleanup validation:

```ryo
fn finish(replace: bool):
	mut owned = int_to_str(42) + " original payload that needs heap storage"
	match replace:
		true:
			owned = int_to_str(7) + " replacement payload that needs heap storage"
			print(owned)
		false:
			return
	print(owned)

fn main():
	finish(false)
	finish(true)
```

Expected output in each of JIT and AOT: two identical lines containing `7 replacement payload that needs heap storage`.

Add a checked-Flow fixture with one dominating owned producer consumed into `x` on one arm and `y` on a disjoint arm. Both arms read their destination. Assert that releases on the `x` path use `Binding(x_home)` and releases on the `y` path use `Binding(y_home)`. Include one match-arm release whose logical `DropOp` requires more than one `PlannedRelease`.

Also cover zero iterations, a taken break, a backedge, a return after replacement, and original/destination parameter storage.

- [ ] **Step 2: Run the regressions and verify RED**

```bash
cargo test -p ryo-frontend ownership::tests::match_::replacement_sibling_return_and_join_read_preserve_cleanup -- --nocapture
cargo test -p ryo-frontend ownership::tests::flow_independence::shared_producer_uses_arm_local_destination_storage -- --nocapture
cargo test -p ryo --test integration_match replacement_sibling_return_and_join_read -- --nocapture
```

Expected: debug cleanup validation reports path double discharge. Release execution can corrupt output or abort. The shared producer resolves both paths to the last assignment's home.

- [ ] **Step 3: Implement generation/seat analysis and per-point plan construction**

Create `seats.rs` with immutable states at every block-entry and step boundary. Use `ValueId` as generation identity and finite sets of seats. Parameters start in their parameter homes. A local home starts uninitialized.

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Seat {
    Value(ValueId),
    Home(PlaceId),
    Displaced,
    Transferred,
    Uninitialized,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SeatState {
    current: std::collections::BTreeMap<PlaceId, std::collections::BTreeSet<ValueId>>,
    uninitialized: std::collections::BTreeSet<PlaceId>,
    seats: std::collections::BTreeMap<ValueId, std::collections::BTreeSet<Seat>>,
}

pub(super) struct SeatAnalysis {
    states: Vec<Vec<SeatState>>,
}

impl SeatAnalysis {
    pub(super) fn analyze(flow: &Flow, cleanup: &FunctionSidecar) -> Result<Self, String>;
    fn storage_options_at(
        &self,
        point: FirePoint,
        drop: &DropOp,
    ) -> Result<Vec<Option<ReleaseStorage>>, String>;
}
```

`states[block][0]` is block-entry state. `states[block][ordinal]` is the state after `ordinal` steps. A block's final state is the state at its terminator. Joins union current generations and seats. They also retain every uninitialized path. Iterate loops to a fixed point over this finite lattice and return an error if a state cannot converge.

Process steps in evaluation order. `BeforeStep` observes the state before that step. `Init` and `Replace` retire displaced homes and seat the written generation. `Mutate` preserves identity. Use `StorageTransfer` to retire source generations at the exact site. For direct parameter operands and Flow reads of parameter places, use the destination local declaration as the new generation. Other moves retain their source generation.

Implement release options. `None` means that a path needs no release because its generation is absent or already transferred. It does not mean static elision.

```rust
fn state_at(&self, point: FirePoint) -> Result<&SeatState, String> {
    self.states
        .get(point.block.0 as usize)
        .and_then(|states| states.get(point.ordinal as usize))
        .ok_or_else(|| format!("invalid cleanup firing point {point:?}"))
}

fn storage_options_at(
    &self,
    point: FirePoint,
    drop: &DropOp,
) -> Result<Vec<Option<ReleaseStorage>>, String> {
    let state = self.state_at(point)?;
    if let Some(home) = drop.binding {
        let mut options = Vec::new();
        if state.uninitialized.contains(&home) {
            options.push(None);
        }
        if state.current.get(&home).is_some_and(|values| !values.is_empty()) {
            options.push(Some(ReleaseStorage::Binding(home)));
        }
        if options.is_empty() {
            return Err(format!("release home {home:?} has no generation at {point:?}"));
        }
        return Ok(options);
    }
    let seats = state.seats.get(&drop.target).ok_or_else(|| {
        format!("release target {:?} is not live at {point:?}", drop.target)
    })?;
    let mut options = Vec::new();
    for seat in seats {
        let option = match seat {
            Seat::Home(home) => Some(ReleaseStorage::Binding(*home)),
            Seat::Value(value) if *value == drop.target => {
                Some(ReleaseStorage::Value(drop.target))
            }
            Seat::Displaced => Some(ReleaseStorage::Value(drop.target)),
            Seat::Transferred | Seat::Uninitialized => None,
            Seat::Value(_) => {
                return Err(format!("release target {:?} has foreign value storage", drop.target));
            }
        };
        if !options.contains(&option) {
            options.push(option);
        }
    }
    Ok(options)
}
```

Preserve exact-generation releases for temporary values and original parameter homes. A current-home release can release different generations on different paths through the same physical home. Validate that an explicit `Some(place)` binding has the required target/home association and reject unrelated bindings.

Construct a `PlannedRelease` only for `Some(storage)` options. If a block-entry release has different predecessor options, emit choices at each predecessor's `PreTerminator`; omit a predecessor whose option is `None`. If a later join point still has conflicting options after intervening steps, reject the schedule as noncanonical. Do not sort or coalesce drops merely to hide conflicts.

Use `PlannedRelease { drop, position, point, storage }` for every choice. Replace the one-storage-per-drop vector with a flat planned-release arena and an index from logical drop to its choices. `releases_for(drop)` returns all choices in deterministic firing-point order. Keep `payloads` associated with logical drops.

Update return and loop-exit scheduling to use generations live at the relevant point instead of function-global last writes. Preserve existing diagnostics and drop order.

- [ ] **Step 4: Adapt validation, inspection, and backend emission to planned releases**

In `cleanup_validation/events.rs`, iterate `PlannedRelease` values. Use each release's `point`, `position`, and `storage` directly instead of indexing one global storage value by logical drop. Keep validation events keyed to the original target and original logical drop for diagnostics.

In `flow/inspect.rs`, print every planned choice with its logical drop, actual position, firing point, and storage.

In backend fire-map construction, iterate planned releases and map their actual positions to emission buckets. Use the planned firing point when selecting storage in `emit_frees` and its callers. Keep a separate `freed_at` slot for every planned choice. Apply static elision per planned choice; do not elide a current-home release because another path has a static value.

Retain TIR-backed emission and `require_body` rejection of transformed execution. Adapt backend tests to assert planned choices and per-edge storage rather than the removed global vector.

- [ ] **Step 5: Run focused, full, and memory-check verification**

```bash
cargo test -p ryo-core flow::cleanup::tests:: -- --nocapture
cargo test -p ryo-frontend ownership::tests::match_::replacement_sibling_return_and_join_read_preserve_cleanup -- --nocapture
cargo test -p ryo-frontend ownership::tests::flow_independence::shared_producer_uses_arm_local_destination_storage -- --nocapture
cargo test -p ryo --test integration_match replacement_sibling_return_and_join_read -- --nocapture
cargo test -p ryo-frontend ownership:: -- --nocapture
cargo test --release -p ryo-frontend ownership:: --quiet
cargo test -p ryo-backend
CARGO_INCREMENTAL=0 cargo test --workspace
./scripts/run_linux_tests.sh
```

Expected: all pass. `finish(false)` prints nothing, and `finish(true)` prints the replacement string twice, so the combined program prints two replacement lines in both JIT and AOT. Shared producers use arm-local destinations. No leak, double free, or validation abort remains.

- [ ] **Step 6: Commit**

```bash
git add ryo-core/src/flow ryo-frontend/src/ownership ryo-backend/src/codegen ryo-backend/tests/binding_identity.rs ryo/tests/integration_match.rs
git commit -m "fix: resolve cleanup from path-local generations"
```

---

### Task 4: Harden sidecar publication and verify the complete migration

**Files:**
- Modify: `ryo-core/src/ownership.rs`
- Modify: `ryo-core/src/ownership/version.rs`
- Modify: `ryo-core/src/flow/cleanup.rs`
- Modify: `ryo-frontend/src/ownership/cleanup.rs`
- Modify: `ryo-backend/tests/binding_identity.rs`
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md`

**Interfaces:**
- Consumes: `SeatAnalysis`, planned releases, and transactional Flow versions from Tasks 1–3.
- Produces: `FunctionSidecar::require_analysis`, sealed-candidate plan resolution, and durable DAG/cleanup contracts.

- [ ] **Step 1: Add stale-sidecar and rollback regressions**

Use a sealed Flow-only sidecar helper in `flow/cleanup.rs` tests, then add these cases:

```rust
fn checked_cleanup_for(flow: &Flow, pool: &InternPool) -> FunctionSidecar {
    let mut cleanup = FunctionSidecar::for_analysis(flow, pool).expect("analysis cleanup");
    cleanup.seal();
    cleanup
}

#[test]
fn cleanup_rejects_a_different_flow_version_and_preserves_the_original() {
    let (flow, pool, sum, other) = sum_fixture();
    let cleanup = checked_cleanup_for(&flow, &pool);
    let sum = ValueId::from_tir(sum);
    let updated = flow
        .transform()
        .replace_value(
            ValueId::from_tir(other),
            TirData::BinOp { lhs: sum, rhs: sum },
        )
        .finish(&pool)
        .expect("valid replacement");
    let error = CleanupPlan::resolve(&updated, &cleanup, &pool)
        .expect_err("old cleanup cannot serve a new Flow identity");
    assert!(error.contains("different Flow version"), "{error}");
    CleanupPlan::resolve(&flow, &cleanup, &pool).expect("original cleanup remains usable");
}

#[test]
fn unsealed_or_edited_cleanup_is_rejected_before_dense_indexing() {
    let (flow, pool, ..) = sum_fixture();
    let mut cleanup = checked_cleanup_for(&flow, &pool);
    cleanup.free_on_reassign.pop();
    let error = CleanupPlan::resolve(&flow, &cleanup, &pool)
        .expect_err("edited cleanup must be rejected");
    assert!(error.contains("changed after publication"), "{error}");
}
```

Add explicit `Some(place)` current-home and `None` exact-generation tests, including a displaced producer, an original parameter, an unrelated parameter/local binding, and a noncanonical join schedule. Verify that failed candidate validation leaves the previous sidecar and plan usable.

- [ ] **Step 2: Run the tests and verify RED**

```bash
cargo test -p ryo-core flow::cleanup::tests::cleanup_rejects_a_different_flow_version_and_preserves_the_original -- --nocapture
cargo test -p ryo-core flow::cleanup::tests::unsealed_or_edited_cleanup_is_rejected_before_dense_indexing -- --nocapture
```

Expected: an old or edited sidecar is accepted, or validation reaches dense indexing before the compatibility error.

- [ ] **Step 3: Enforce Flow-only sidecar identity and sealed publication**

Add the Flow-only validation boundary:

```rust
pub fn require_analysis(
    &self,
    flow: &crate::flow::Flow,
    pool: &crate::types::InternPool,
) -> Result<(), String> {
    flow.require_analysis(pool)?;
    self.require_unchanged()?;
    if self.flow_identity != Some(flow.identity()) {
        return Err("cleanup belongs to a different Flow version".into());
    }
    let arena_len = flow.values().len();
    if self.free_on_reassign.len() != arena_len
        || self.assign_binding.len() != arena_len
        || self.consumed_concat_lhs.len() != arena_len
        || self.field_free_on_reassign.len() != arena_len
    {
        return Err("cleanup dense tables belong to a different value arena".into());
    }
    Ok(())
}
```

Call `cleanup.require_analysis(flow, pool)` at the start of `CleanupPlan::resolve`, before reading any dense table. Keep `require_flow(tir, flow)` at the TIR-backed backend boundary.

Seal the candidate before debug validation so validation can resolve its plan. Attach the validation summary, then seal again:

```rust
sidecar.seal();
#[cfg(debug_assertions)]
{
    let summary = super::cleanup_validation::validate_cleanup(
        ctx.regions,
        ctx.flow,
        ctx.pool,
        own,
        sidecar,
        ctx.reassign_orders,
        !_sink.has_errors(),
    );
    sidecar.validation = Some(summary);
}
sidecar.seal();
```

A failed candidate remains local to ownership analysis and cannot replace a previously published sidecar.

Update `guide_compiler.md` and `pipeline_migration.md` with complete use sites, statement roots, generation/seat analysis, planned releases, explicit `DropOp.binding` intent, and the remaining backend migration. Do not close I-286 or delete the temporary design and plans yet.

- [ ] **Step 4: Run every required gate and fresh reviews**

```bash
cargo test -p ryo-core flow::availability_tests:: -- --nocapture
cargo test -p ryo-core flow::token_tests:: -- --nocapture
cargo test -p ryo-core flow::cleanup::tests:: -- --nocapture
cargo test -p ryo-frontend ownership:: -- --nocapture
cargo test --release -p ryo-frontend ownership:: --quiet
cargo test -p ryo-backend
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
git diff --check
./scripts/run_linux_tests.sh
```

Stage all new source files, then run:

```bash
coderabbit review --agent --fresh
```

Expected: all tests and checks pass. Independent spec/quality review has no open Critical or Important finding. CodeRabbit has no confirmed in-scope finding unfixed. Performance-only findings are recorded rather than optimized in this stage.

- [ ] **Step 5: Commit**

```bash
git add ryo-core/src/ownership.rs ryo-core/src/ownership/version.rs ryo-core/src/flow/cleanup.rs ryo-frontend/src/ownership/cleanup.rs ryo-backend/tests/binding_identity.rs docs/dev/guide_compiler.md docs/dev/architectural_fixes/pipeline_migration.md
git commit -m "fix: enforce cleanup identity across Flow versions"
```
