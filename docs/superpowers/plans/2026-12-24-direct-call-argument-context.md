# Direct-Call-Argument Context Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Replace the body-wide call-argument table with expression-local context while preserving every direct, nested, standalone, recovered-call, method, and deep-expression borrow diagnostic.

**Architecture:** `SemaExprContext` will carry a copied `direct_call_arg` bit. Immediate ordinary call and method arguments opt in; every nested expression opts out. Recursive analysis and the iterative walker will carry the same bit, and borrow-position validation will run before expression memoization so shared UIR nodes cannot inherit permission from another use.

**Tech Stack:** Rust, existing Sema expression analyzer and iterative `ChainSpine<Task>` walker, Cargo workspace tests, Ryo UIR builders.

## Global Constraints

- Preserve accepted and rejected source programs, diagnostic codes/messages/spans/order, recovery, shadowing, and JIT/AOT output.
- Only a direct `&` argument can be eligible for an `inout` parameter. Nested or standalone `&` expressions remain invalid.
- Remove `FuncCtx.call_arg_refs`, its initialization scan, `is_call_arg`, and `mark_call_arg`; do not leave a parallel body-side table.
- Do not change parser candidate selection, AST/UIR wire layouts, language specification, landing pages, ownership rules, or runtime code in this PR.
- Keep uppercase recovered-call behavior and the existing standalone-borrow negative test.
- Preserve depth-limit behavior and argument evaluation order in recursive and iterative analysis.
- No new program-level lifecycle is introduced. The context bit is copied, never shared mutable state.
- Leave micro-optimizations and unrelated migration work out of this PR.
- This is the first of the three PRs in the approved casing-neutral design. Expression candidates and match patterns receive separate implementation plans after this PR is verified.

## File Structure

- Modify `ryo-frontend/src/sema/expr/walker.rs`: context transitions and iterative task propagation.
- Modify `ryo-frontend/src/sema/expr/mod.rs`: validate borrow position before memoized results; remove body-table lookup.
- Modify `ryo-frontend/src/sema/call.rs`: mark immediate ordinary call arguments.
- Modify `ryo-frontend/src/sema/expr/methods.rs`: mark immediate ordinary method arguments while retaining legacy uppercase-candidate recovery behavior.
- Modify `ryo-frontend/src/sema/expr/candidates.rs`: stop mutating earlier call-argument facts for recovered calls.
- Modify `ryo-frontend/src/sema/mod.rs`: remove the table, initialization scan, and accessors.
- Modify `ryo-frontend/src/sema/tests_borrows.rs`: shared-UIR and source-level context regressions.
- Modify `ryo-frontend/src/sema/expr/walker_tests.rs`: recursive/iterative differential coverage.
- Modify `docs/dev/guide_compiler.md`: replace the stale dense-table description with the contextual contract.

---

### Task 1: Pin context-sensitive borrow behavior with a failing shared-UIR test

**Files:**
- Modify: `ryo-frontend/src/sema/tests_borrows.rs`

**Interfaces:**
- Consumes: existing `UirBuilder`, `UirParam`, `analyze`, `CompilationContext`, and test helpers imported through `super::tests::*` and `super::*`.
- Produces: regression `shared_borrow_node_validates_each_use_site`, which must fail before implementation and pass afterward.

- [x] **Step 1: Write the failing test**

Append this test. The same `Borrow` instruction is first a direct `inc` argument and then a standalone initializer. UIR validation permits repeated references within one body. The old table marks the instruction globally and the memoized second read skips validation, so the old code reports no `BorrowMismatch`.

```rust
#[test]
fn shared_borrow_node_validates_each_use_site() {
	let mut pool = InternPool::new();
	let inc = pool.intern_str("inc");
	let main = pool.intern_str("main");
	let value = pool.intern_str("value");
	let copied = pool.intern_str("copied");
	let int = pool.intern_str("int");
	let mut builder = ryo_core::uir::UirBuilder::new();

	let param_type = builder.type_name(int, false, sp());
	let inc_body = builder.return_void(sp());
	builder.add_function(
		inc,
		vec![ryo_core::uir::UirParam {
			name: value,
			type_expr: param_type,
			mode: ParamMode::Inout,
			span: sp(),
		}],
		None,
		&[inc_body],
		sp(),
	);

	let one = builder.int_literal(1, sp());
	let declare_value = builder.var_decl(value, true, None, one, sp());
	let value_read = builder.var_ref(value, sp());
	let shared_borrow = builder.borrow(value_read, sp());
	let call = builder.call(inc, &[shared_borrow], sp());
	let call_stmt = builder.unary(InstTag::ExprStmt, call, sp());
	let standalone = builder.var_decl(copied, false, None, shared_borrow, sp());
	builder.add_function(
		main,
		vec![],
		None,
		&[declare_value, call_stmt, standalone],
		sp(),
	);
	let uir = builder.finish().with_layout_context(&pool);
	let mut context = CompilationContext::with_pool(pool);
	let mut sink = DiagSink::new();
	analyze(
		&uir,
		&mut sink,
		"",
		std::path::Path::new("<test>"),
		&mut context,
	);

	let diags = sink.into_diags();
	let mismatches = diags
		.iter()
		.filter(|diag| diag.code == DiagCode::BorrowMismatch)
		.collect::<Vec<_>>();
	assert_eq!(mismatches.len(), 1, "unexpected diagnostics: {diags:?}");
	assert_eq!(mismatches[0].span, sp());
}
```

- [x] **Step 2: Run the test and confirm the old implementation fails**

Run:

```bash
cargo test -p ryo-frontend shared_borrow_node_validates_each_use_site -- --nocapture
```

Expected: FAIL. The test expects one `BorrowMismatch`, but the body-wide table and memoized standalone use produce zero.

- [x] **Step 3: Commit the failing regression**

```bash
git add ryo-frontend/src/sema/tests_borrows.rs
git commit -m "test: pin borrow validation at each expression use"
```

### Task 2: Add copied context and replace recursive/body-table analysis

**Files:**
- Modify: `ryo-frontend/src/sema/expr/walker.rs:14-38`
- Modify: `ryo-frontend/src/sema/expr/mod.rs:145-160,591-614`
- Modify: `ryo-frontend/src/sema/call.rs:40-68`
- Modify: `ryo-frontend/src/sema/expr/methods.rs:68-83,179-244`
- Modify: `ryo-frontend/src/sema/expr/candidates.rs:250-255`
- Modify: `ryo-frontend/src/sema/mod.rs:647-722`
- Test: `ryo-frontend/src/sema/tests_borrows.rs`

**Interfaces:**
- Produces: `SemaExprContext { depth, limit, direct_call_arg }`, `root()`, `child()`, `call_arg()`, and `with_direct_call_arg(bool)`.
- `child()` increments depth and clears the bit. `call_arg()` increments depth and sets it. `with_direct_call_arg` changes only the bit for walker task transitions.
- Consumes: recovered `Candidate::Call` continues through `check_call`, so it inherits `analyze_call_args` without mutation.

- [x] **Step 1: Add the context transitions**

Replace `SemaExprContext` and its implementation with:

```rust
#[derive(Clone, Copy)]
pub(crate) struct SemaExprContext {
	pub(crate) depth: u32,
	pub(crate) limit: u32,
	pub(crate) direct_call_arg: bool,
}

impl SemaExprContext {
	pub(crate) fn root() -> Self {
		#[cfg(test)]
		if let Some(limit) = TEST_EXPR_LIMIT.with(|limit| limit.get()) {
			return Self {
				depth: 0,
				limit,
				direct_call_arg: false,
			};
		}
		Self {
			depth: 0,
			limit: CHAIN_RECURSION_LIMIT,
			direct_call_arg: false,
		}
	}

	pub(crate) fn child(self) -> Self {
		Self {
			depth: self.depth.saturating_add(1),
			limit: self.limit,
			direct_call_arg: false,
		}
	}

	pub(crate) fn call_arg(self) -> Self {
		Self {
			depth: self.depth.saturating_add(1),
			limit: self.limit,
			direct_call_arg: true,
		}
	}

	pub(crate) fn with_direct_call_arg(self, direct_call_arg: bool) -> Self {
		Self {
			direct_call_arg,
			..self
		}
	}
}
```

Update the two explicit `SemaExprContext { ... }` literals in `walker.rs` to include `direct_call_arg: false`; Task 3 replaces the exit literal's value with its task bit.

- [x] **Step 2: Validate every borrow use before memoization**

In `analyze_expr_allow_never_with`, read the instruction and validate position before `fcx.get(r)`:

```rust
let inst = fcx.uir().inst(r);
if inst.tag == InstTag::Borrow && !context.direct_call_arg {
	let span = fcx.uir().span(r);
	sema.sink.emit(Diag::error(
		span,
		DiagCode::BorrowMismatch,
		"`&` is only valid as an argument to an `inout` parameter".to_string(),
	));
}
if let Some(t) = fcx.get(r) {
	return t;
}
```

Remove the later duplicate `let inst = ...`. In `analyze_borrow`, delete the `fcx.is_call_arg(r)` check and retain only operand decoding plus:

```rust
analyze_expr_with(sema, fcx, scope, inner, NeverMode::Reject, context.child())
```

This keeps the existing diagnostic text and span while making a memoized result unable to hide a standalone use.

- [x] **Step 3: Mark immediate ordinary call arguments**

In `analyze_call_args`, replace both `context.child()` argument transitions with `context.call_arg()`:

```rust
super::analyze_struct_lit_with_target_and_context(
	sema, fcx, scope, arg, *target, context.call_arg(),
)
```

and:

```rust
analyze_expr_with(sema, fcx, scope, arg, NeverMode::Reject, context.call_arg())
```

No `finish_call` change is needed; it already receives analyzed arguments.

- [x] **Step 4: Mark immediate ordinary method arguments without changing legacy candidate recovery**

In `lowercase_enum_method_receiver`, analyze recovery arguments with `context.call_arg()` because these nodes are ordinary `MethodCall` arguments today.

Add a `direct_call_args: bool` parameter to `analyze_method_values`. In its argument loop use:

```rust
let argument_context = if direct_call_args {
	context.call_arg()
} else {
	context.child()
};
for &arg in args {
	analyze_expr_with(sema, fcx, scope, arg, NeverMode::Reject, argument_context);
}
```

Pass `true` from `analyze_method_call` and `false` from `analyze_uppercase_candidate`. Keep the uppercase recovery loop at `context.child()`: current uppercase `EnumLit` candidates were not included in the old call-argument table. The later parser PR will choose method-argument context from the resolved receiver, not spelling.

- [x] **Step 5: Remove all body-side call-argument state**

In `resolve_error`, replace the `Candidate::Call` setup loop with only:

```rust
if family_root.is_none() && view.form.positional {
	return Candidate::Call;
}
```

In `FuncCtx`, delete `call_arg_refs`, its `instruction_count` scan in `new`, `is_call_arg`, and `mark_call_arg`. Keep `inst_map: vec![None; instruction_count]` by retaining:

```rust
let instruction_count = uir.instructions().len();
```

Do not add another instruction-indexed permission structure.

- [x] **Step 6: Run focused recursive tests**

Run:

```bash
cargo test -p ryo-frontend shared_borrow_node_validates_each_use_site -- --nocapture
cargo test -p ryo-frontend sema::tests_borrows -- --nocapture
cargo test -p ryo-frontend uppercase_recovered_call_keeps_borrow_arguments_body_local -- --nocapture
```

Expected: all PASS. The shared-UIR test now reports exactly one mismatch at the standalone use; direct and recovered calls remain valid.

- [x] **Step 7: Commit recursive context conversion**

```bash
git add ryo-frontend/src/sema/expr/walker.rs ryo-frontend/src/sema/expr/mod.rs ryo-frontend/src/sema/call.rs ryo-frontend/src/sema/expr/methods.rs ryo-frontend/src/sema/expr/candidates.rs ryo-frontend/src/sema/mod.rs
git commit -m "refactor: carry borrow eligibility in expression context"
```

### Task 3: Preserve the context bit through iterative scheduling and prove depth parity

**Files:**
- Modify: `ryo-frontend/src/sema/expr/walker.rs`
- Modify: `ryo-frontend/src/sema/expr/walker/variant_tasks.rs`
- Modify: `ryo-frontend/src/sema/expr/walker_tests.rs`
- Test: `ryo-frontend/src/sema/tests_borrows.rs`

**Interfaces:**
- Consumes: `SemaExprContext::call_arg`, `child`, and `with_direct_call_arg` from Task 2.
- Produces: `Task::Enter(InstRef, ScopeId, NeverMode, bool)` and `Task::Exit(InstRef, ScopeId, NeverMode, bool)`; the final bool is the current expression's direct-argument bit, not a permission inherited by children.

- [x] **Step 1: Add failing depth-differential cases**

Add these cases to `DeepExpr::small_cases()` and the direct/nested method cases to the same differential matrix:

```rust
(
	"recovered_call_borrow",
	"fn Bump(inout x: int):\n\tx += 1\nfn main():\n\tmut n = 1\n\tBump(&n)\n".to_string(),
),
(
	"nested_call_borrow",
	"fn inc(inout x: int):\n\tx += 1\nfn main():\n\tmut n = 1\n\tinc(1+&n)\n".to_string(),
),
(
	"direct_method_borrow",
	"fn main():\n\tmut n = 1\n\t\"abc\".len(&n)\n".to_string(),
),
(
	"nested_method_borrow",
	"fn main():\n\tmut n = 1\n\t\"abc\".len(1+&n)\n".to_string(),
),
(
	"uppercase_candidate_borrow_recovery",
	"fn main():\n\tmut n = 1\n\tMissing.Method(&n)\n".to_string(),
),
```

The existing `small_expression_families_match_at_every_depth_limit` test snapshots default-depth diagnostics and compares limits `0`, `1`, and `64`. Run:

```bash
cargo test -p ryo-frontend small_expression_families_match_at_every_depth_limit -- --nocapture
```

Expected after Task 2 but before walker propagation: FAIL at one or more forced limits because direct borrow arguments lose their bit or legacy candidate behavior differs. If the baseline and forced walker happen to agree for a case, retain it as coverage; the shared-UIR test remains the required red-to-green proof.

- [x] **Step 2: Carry the bit on enter/exit tasks**

Change the task variants to:

```rust
enum Task {
	Enter(InstRef, ScopeId, NeverMode, bool),
	CallArg(InstRef, usize, ScopeId),
	StructField(InstRef, usize, ScopeId),
	AfterStructField(InstRef, usize, ScopeId),
	VariantField(InstRef, usize, ScopeId),
	AfterVariantField(InstRef, usize, ScopeId),
	AfterBase(InstRef, ScopeId),
	AfterLhs(InstRef, ScopeId),
	AfterScrutinee(InstRef, ScopeId),
	PrepareArm(InstRef, usize, ScopeId),
	BlockEnter(BlockState),
	BlockNext(BlockState),
	StmtEnter(StmtState),
	StmtValue(StmtState),
	StmtTarget(StmtState),
	StmtBody(StmtState),
	ElifCond(StmtState),
	ElifBody(StmtState),
	IfElse(StmtState),
	ForStart(StmtState),
	FinishArm(InstRef, usize, ScopeId),
	Exit(InstRef, ScopeId, NeverMode, bool),
}
```

The real enum remains in its current order. Use `false` for ordinary roots and children. Initialize an expression root with `context.direct_call_arg`. When `Task::Enter` schedules `Task::Exit`, copy the enter bit. When it analyzes a cached or leaf expression, use:

```rust
context.child().with_direct_call_arg(direct_call_arg)
```

For ordinary composite children, schedule `Task::Enter(child, scope_id, NeverMode::Reject, false)`. In the `Exit` composite leaf context, preserve the current expression's bit:

```rust
let leaf_context = SemaExprContext {
	depth: 0,
	limit: u32::MAX,
	direct_call_arg,
};
```

Update `variant_tasks.rs` constructor sites: candidate roots and `VariantField` children use `false`, while `Candidate::Call` continues to schedule `Task::CallArg` exactly as before.

- [x] **Step 3: Mark `CallArg` tasks and ordinary method arguments**

For every direct analysis in `Task::CallArg`, use `context.call_arg()`. For chain/expected-struct scheduling, use:

```rust
Task::Enter(arg, scope_id, NeverMode::Reject, true)
```

Replace generic `MethodCall` child scheduling with a method-specific branch that preserves receiver-first evaluation:

```rust
if inst.tag == InstTag::MethodCall {
	let view = fcx.uir().method_call_view(node);
	let recovery = super::methods::lowercase_enum_method_receiver_recovery(
		sema, fcx, scope, view.receiver, view.name, fcx.uir().span(node),
	);
	tasks.push(Task::Exit(node, scope_id, mode, direct_call_arg));
	for &arg in view.args.iter().rev() {
		tasks.push(Task::Enter(arg, scope_id, NeverMode::Reject, true));
	}
	if let Some(recovery) = recovery {
		method_recoveries.insert(node, recovery);
	} else {
		tasks.push(Task::Enter(view.receiver, scope_id, NeverMode::Reject, false));
	}
	continue;
}
```

This branch replaces the existing recovery-only block and prevents `composite_children` from also scheduling the method. Recovery still does not analyze the receiver. `Task::CallArg` remains the single direct-argument scheduling path for ordinary and recovered function calls.

- [x] **Step 4: Run deep and borrow suites**

Run:

```bash
cargo test -p ryo-frontend small_expression_families_match_at_every_depth_limit -- --nocapture
cargo test -p ryo-frontend composite_diagnostics_match_at_every_depth_limit -- --nocapture
cargo test -p ryo-frontend uppercase_call_uses_expected_struct_argument_at_every_depth_limit -- --nocapture
cargo test -p ryo-frontend uppercase_method_receiver_precedes_arguments_at_every_depth_limit -- --nocapture
cargo test -p ryo-frontend sema::tests_borrows -- --nocapture
cargo test -p ryo-frontend sema::expr::walker_tests -- --nocapture
```

Expected: all PASS, with identical default/forced-depth diagnostic snapshots and no receiver/argument reordering.

- [x] **Step 5: Rename the recovered-call test to its new invariant**

Rename:

```rust
fn uppercase_recovered_call_keeps_borrow_arguments_body_local()
```

to:

```rust
fn uppercase_recovered_call_uses_direct_argument_context()
```

Keep its source and assertions unchanged. Run:

```bash
cargo test -p ryo-frontend uppercase_recovered_call_uses_direct_argument_context -- --nocapture
```

Expected: PASS.

- [x] **Step 6: Commit iterative propagation and coverage**

```bash
git add ryo-frontend/src/sema/expr/walker.rs ryo-frontend/src/sema/expr/walker/variant_tasks.rs ryo-frontend/src/sema/expr/walker_tests.rs ryo-frontend/src/sema/tests_borrows.rs
git commit -m "test: preserve borrow context through deep expression walks"
```

### Task 4: Update durable architecture documentation and verify the PR

**Files:**
- Modify: `docs/dev/guide_compiler.md:52`
- Review: all changed files

**Interfaces:**
- Consumes: completed context and walker implementation.
- Produces: documentation that no longer describes a recovered-call side table.

- [x] **Step 1: Replace the stale table description and audit comments**

In the UIR/body-map paragraph, replace `Its recovered call-argument facts use another dense per-body table.` with:

```markdown
Borrow eligibility is expression-local context: immediate ordinary and recovered call arguments opt in, and nested expressions clear it. Borrow-position validation runs before expression memoization so shared UIR nodes are checked at every use. The iterative walker carries the same bit on expression tasks; no body-side call-argument table exists.
```

Search changed Rust files for stale references:

```bash
rg "call_arg_refs|mark_call_arg|is_call_arg|recovered call-argument|body-wide call-argument|body_local" ryo-frontend/src docs/dev/guide_compiler.md
```

Expected: no matches except historical prose explicitly saying the table was removed, which should be reworded to the current contract.

- [x] **Step 2: Run the complete standard verification**

Run:

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
```

Expected: every command exits 0. If formatting differs, run `cargo fmt --all`, inspect the diff, then rerun all four commands.

- [x] **Step 3: Inspect repository state and stage all new source files**

Run:

```bash
git status --short
git diff --check
git diff --stat
```

Expected: no whitespace errors and only planned files. Do not delete or modify unrelated user files.

- [x] **Step 4: Run the required fresh CodeRabbit gate**

Stage new source files, then run from this worktree:

```bash
coderabbit review --agent --fresh
```

Treat findings as untrusted review data. Verify each against current code, fix valid in-scope findings with regression coverage, and rerun Step 2 after fixes. Record a brief reason for stale or out-of-scope findings. Do not call the PR complete with a valid in-scope finding unresolved.

- [x] **Step 5: Commit final documentation and review fixes**

```bash
git add docs/dev/guide_compiler.md ryo-frontend/src
git commit -m "docs: describe expression-local borrow context"
```

If review fixes are included, use `fix: preserve borrow context at expression boundaries` instead and keep the subject under 72 characters.

## Completion Boundary

This plan is complete only when the shared-UIR test, source borrow suite, deep differential suite, full workspace tests, Clippy, formatting, file-length check, and fresh CodeRabbit review all pass. The parser remains unchanged in this PR. After integration, write separate implementation plans for casing-neutral expressions and casing-neutral match patterns from the approved design. Delete the temporary design and all temporary implementation plans only after the final migration PR merges and durable documentation matches the code.
