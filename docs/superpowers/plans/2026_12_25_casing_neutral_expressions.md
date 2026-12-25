# Casing-Neutral Expressions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove ASCII-case checks from expression candidate selection while preserving every accepted/rejected program, diagnostic, recovery path, call argument rule, and execution result.

**Architecture:** Keep the existing `ErrorConstruct` and `VariantConstruct` representations. Add small candidate-level recovery enums to AST and UIR, resolve ordinary names/methods through existing Sema fallbacks, and reserve nominal construction for candidates without recovery metadata. Preserve legacy generic parse errors with structured `Rich::expected_found` diagnostics and a scoped function-body marker in `ParseState`.

**Tech Stack:** Rust, Chumsky 0.13, existing AST/UIR arenas and wire encoders, Sema candidate resolution and iterative expression walker, Cargo tests, Divan parser benchmarks.

## Global Constraints

- Preserve accepted and rejected source programs, diagnostic codes/messages/spans/order, recovery, shadowing, nominal fallback precedence, and JIT/AOT output.
- Do not accept lowercase nominal declarations or constructions that are invalid today.
- Keep PascalCase declaration checks. Do not change the language specification or landing reference.
- Reuse existing candidate nodes and semantic fallbacks. Do not add a unified unresolved-name IR or a semantic UIR-rewrite prepass.
- `ErrorConstruct` handles every direct call and bare name; `VariantConstruct` handles every qualified call/construction on a bare receiver. Computed receivers keep `MethodCall`; bare unit field accesses keep `FieldAccess`.
- Parser case checks may only attach legacy recovery metadata or preserve declaration-name diagnostics. They must not select the AST/UIR candidate kind.
- Candidate metadata is immutable after AstGen and distinct from `mixed_fields`.
- `UnqualifiedName` always selects variable/function resolution, `MethodCall` always selects value-receiver method resolution, and `RejectedSyntax` always produces recovery TIR without semantic constructor resolution or argument diagnostics.
- Default recovery preserves the current UIR wire words. UIR and TIR layouts remain separate.
- Preserve direct/nested/recovered-call borrow behavior and all depth-limit differential snapshots.
- Keep match-pattern grammar unchanged in this PR. Do not close I-297 or delete the temporary spec/plans in this PR.
- No Flow, ownership, runtime, caching, parallelism, or micro-optimization work.

## File Structure

- `ryo-core/src/ast/stmts.rs`: AST candidate metadata and candidate structs.
- `ryo-core/src/ast.rs`: candidate builder signatures and metadata preservation.
- `ryo-core/src/uir/wires.rs`: recovery discriminants in the existing variant form word.
- `ryo-core/src/uir/wire_fixtures.rs`: literal recovery wire fixtures.
- `ryo-frontend/src/astgen.rs`, `astgen/errors.rs`, `astgen/variants.rs`: immutable AST-to-UIR recovery conversion.
- `ryo-frontend/src/grammar.rs`, `grammar/errors.rs`, `grammar/enums.rs`, `grammar/statements.rs`: casing-neutral candidate parsing, recovery diagnostics, and function-body context cleanup.
- `ryo-frontend/src/sema/expr/candidates.rs`, `variants.rs`, `methods.rs`, `errors.rs`, `walker/variant_tasks.rs`: declaration/scope-based resolution and legacy method argument context.
- `ryo-frontend/src/sema/error_inference.rs` and `sema/expr/candidates.rs`: direct-call graph compatibility for unified candidates.
- Grammar, AstGen, Sema, and walker test files: exact AST/UIR shapes and behavior matrix.
- `docs/dev/guide_compiler.md`: only update if implementation makes an existing statement stale; I-297 remains open.

---

### Task 1: Add candidate recovery metadata and pin its UIR wire representation

**Files:**
- Modify `ryo-core/src/ast/stmts.rs`
- Modify `ryo-core/src/ast.rs`
- Modify `ryo-core/src/uir/wires.rs`
- Modify `ryo-core/src/uir/wire_fixtures.rs`
- Modify `ryo-frontend/src/astgen.rs`
- Modify `ryo-frontend/src/astgen/errors.rs`
- Modify `ryo-frontend/src/astgen/variants.rs`
- Modify existing `UirVariantForm` literals in `ryo-core/src/uir.rs`, `ryo-core/src/uir/body_map.rs`, and `ryo-frontend/src/sema/expr/candidates.rs`

**Interfaces:**
- AST: `CandidateRecovery::{None, UnqualifiedName, MethodCall, RejectedSyntax}` with `Default = None`.
- UIR: `UirCandidateRecovery` with the same variants and `Default = None`.
- `UirVariantForm` gains `recovery: UirCandidateRecovery`; bits 3–4 of the existing flags word encode the four states. Bits 0–2 retain their meanings.
- AST builders take `recovery` before `span`; AstGen converts with `candidate_recovery(ast::CandidateRecovery) -> UirCandidateRecovery`.

- [ ] **Step 1: Write the failing literal wire test**

Add to `ryo-core/src/uir/wire_fixtures.rs`:

```rust
#[test]
fn candidate_recovery_wire_fixture() {
    for (recovery, flags) in [
        (UirCandidateRecovery::None, 0),
        (UirCandidateRecovery::UnqualifiedName, 8),
        (UirCandidateRecovery::MethodCall, 16),
        (UirCandidateRecovery::RejectedSyntax, 24),
    ] {
        let form = UirVariantForm {
            positional: false,
            named_parens: false,
            mixed_fields: false,
            recovery,
        };
        let mut extra = Vec::new();
        let range = variant_extra::encode_error(
            &mut extra,
            None,
            None,
            form,
            &[],
        );
        assert_eq!(extra, vec![u32::MAX, u32::MAX, flags, 0]);
        assert_eq!(range, ExtraRange { offset: 0, len: 4 });
        let (_, _, view) = variant_extra::decode_error(&extra);
        assert_eq!(view.form, form);
    }
}
```

Run `cargo test -p ryo-core candidate_recovery_wire_fixture -- --nocapture`. Expected: FAIL because the recovery type and field do not exist.

- [ ] **Step 2: Implement both recovery enums and the two-bit wire**

In `ast/stmts.rs`, add:

```rust
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CandidateRecovery {
    #[default]
    None,
    UnqualifiedName,
    MethodCall,
    RejectedSyntax,
}
```

Add `pub recovery: CandidateRecovery` to `VariantConstruct` and `ErrorConstruct`. Leave `VariantArgs` unchanged.

In `uir/wires.rs`, add:

```rust
pub const RECOVERY_SHIFT: u32 = 3;
pub const RECOVERY_MASK: u32 = 0b11 << RECOVERY_SHIFT;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum UirCandidateRecovery {
    #[default]
    None = 0,
    UnqualifiedName = 1,
    MethodCall = 2,
    RejectedSyntax = 3,
}
```

Add `recovery` to `UirVariantForm`. Include `(self.recovery as u32) << RECOVERY_SHIFT` in `flags()`, and decode with:

```rust
let recovery = match (flags & RECOVERY_MASK) >> RECOVERY_SHIFT {
    0 => UirCandidateRecovery::None,
    1 => UirCandidateRecovery::UnqualifiedName,
    2 => UirCandidateRecovery::MethodCall,
    _ => UirCandidateRecovery::RejectedSyntax,
};
```

Add `recovery: UirCandidateRecovery::None` to every existing explicit `UirVariantForm` literal. Default forms and existing literal wire words must not change.

- [ ] **Step 3: Thread recovery through AST builders and AstGen**

Use these signatures:

```rust
pub fn variant_construct(
    &mut self,
    enum_name: Ident,
    variant: Ident,
    args: Option<VariantArgs>,
    recovery: CandidateRecovery,
    span: Span,
) -> ExprId

pub fn promote_ident_to_variant_construct(
    &mut self,
    id: ExprId,
    variant: Ident,
    args: Option<VariantArgs>,
    recovery: CandidateRecovery,
    span: Span,
) -> ExprId

pub fn error_construct(
    &mut self,
    name: Ident,
    args: Option<VariantArgs>,
    recovery: CandidateRecovery,
    span: Span,
) -> ExprId

pub fn promote_ident_to_error_construct(
    &mut self,
    id: ExprId,
    recovery: CandidateRecovery,
) -> ExprId
```

Store `recovery` in both AST structs. Add this conversion in `astgen.rs` and import `UirCandidateRecovery`:

```rust
pub(super) fn candidate_recovery(
    recovery: ast::CandidateRecovery,
) -> UirCandidateRecovery {
    match recovery {
        ast::CandidateRecovery::None => UirCandidateRecovery::None,
        ast::CandidateRecovery::UnqualifiedName => UirCandidateRecovery::UnqualifiedName,
        ast::CandidateRecovery::MethodCall => UirCandidateRecovery::MethodCall,
        ast::CandidateRecovery::RejectedSyntax => UirCandidateRecovery::RejectedSyntax,
    }
}
```

In `astgen/errors.rs`, add `recovery` to `ErrorState`, initialize it from `c.recovery`, and include `recovery: candidate_recovery(state.recovery)` in the final form. The unit path uses `c.recovery` directly instead of `UirVariantForm::default()`.

In `astgen/variants.rs`, include `recovery: candidate_recovery(state.c.recovery)` in the final form. Keep argument lowering order unchanged.

- [ ] **Step 4: Run the wire and existing AstGen tests**

Run:

```bash
cargo test -p ryo-core candidate_recovery_wire_fixture -- --nocapture
cargo test -p ryo-core uir::wire_fixtures -- --nocapture
cargo test -p ryo-frontend astgen:: -- --nocapture
```

Expected: PASS. Existing fixture words are unchanged; new flags are 0, 8, 16, and 24.

- [ ] **Step 5: Commit the recovery representation**

```bash
git add ryo-core/src/ast/stmts.rs ryo-core/src/ast.rs ryo-core/src/uir.rs ryo-core/src/uir ryo-frontend/src/astgen.rs ryo-frontend/src/astgen ryo-frontend/src/sema/expr/candidates.rs
git commit -m "refactor: add candidate recovery metadata"
```

### Task 2: Unify direct calls and bare names without changing name resolution

**Files:**
- Modify `ryo-frontend/src/grammar/errors.rs`
- Modify `ryo-frontend/src/grammar/error_tests.rs`
- Modify `ryo-frontend/src/astgen/tests.rs`
- Modify `ryo-frontend/src/sema/expr/candidates.rs`
- Modify `ryo-frontend/src/sema/tests_errors.rs`
- Modify `ryo-frontend/src/sema/tests_error_inference.rs`
- Update grammar tests that assert `ExprKind::Call` for lowercase source calls

**Interfaces:**
- Non-uppercase direct names still produce `ErrorConstruct`, with `recovery = UnqualifiedName`.
- `resolve_error` handles that metadata before all nominal checks: no args means `Candidate::Variable`; any args mean `Candidate::Call`.
- `unqualified_call_candidate_name` treats `UnqualifiedName` exactly like the old `InstTag::Call`, including named/mixed recovery and names also present in error tables.

- [ ] **Step 1: Add failing AST compatibility tests**

Add to `grammar/error_tests.rs`:

```rust
#[test]
fn lowercase_direct_call_is_an_unqualified_candidate() {
    let (ast, pool) = lex_and_parse("foo(1)\n").unwrap();
    let candidate = error_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(candidate.name.name), "foo");
    assert_eq!(candidate.recovery, CandidateRecovery::UnqualifiedName);
    let args = candidate.args.expect("call arguments");
    assert!(args.positional.is_some());
    assert!(!args.named_parens);
}

#[test]
fn lowercase_named_call_preserves_fields_and_legacy_recovery() {
    let (ok, ast, errs, _pool) = lex_and_parse_recovering("foo(value=1)\n");
    assert!(ok);
    assert_eq!(errs.len(), 1);
    let candidate = error_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(candidate.recovery, CandidateRecovery::UnqualifiedName);
    let args = candidate.args.expect("named arguments");
    assert!(args.named_parens);
    assert!(args.named.is_some());
}

#[test]
fn lowercase_bare_name_is_an_unqualified_candidate() {
    let (ast, _pool) = lex_and_parse("foo\n").unwrap();
    let candidate = error_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(candidate.recovery, CandidateRecovery::UnqualifiedName);
    assert!(candidate.args.is_none());
}
```

Run `cargo test -p ryo-frontend lowercase_ -- --nocapture`. Expected: the new tests fail because lowercase forms are `Call` or `Ident`.

- [ ] **Step 2: Make direct parsing casing-neutral**

Make `is_uppercase_name` `pub(super)` in `grammar/errors.rs`. In `call_or_error_construct_parser`:

- Keep `reject_hidden_alternative` only for uppercase names, preserving current `Ok`/`Err` behavior.
- Build `ErrorConstruct` for every case with `recovery = UnqualifiedName` for non-uppercase names and `None` otherwise.
- For lowercase named-only args, emit the old `NamedArgInParens { enum_name: None, variant: None }` for every named occurrence, preserve named fields and `named_parens = true`.
- For lowercase mixed args, emit that same generic diagnostic for each named occurrence, preserve values in source order, and set `mixed_fields = true`. Do not emit the uppercase mixed-payload message.
- Keep the existing uppercase positional, named, and mixed paths byte-for-byte in behavior.

In `finish_error_candidate`, use this new `bare_ident` helper:

```rust
fn bare_ident<'a, 'b, I>(expr: ExprId, e: &mut Mx<'a, 'b, I>) -> Option<Ident>
where
    I: ValueInput<'a, Token = Token, Span = SimpleSpan>,
{
    let name = match e.state().expr(expr).kind {
        ExprKind::Ident(name) => name,
        _ => return None,
    };
    Some(Ident::new(name, e.state().expr_span(expr)))
}
```

Promote every bare identifier with `UnqualifiedName` when `is_uppercase_name` is false and `None` otherwise. Delete `type_name_ident`; do not leave a case-based alias.

- [ ] **Step 3: Select legacy resolution from metadata**

At the start of `resolve_error`, before `mixed_fields` and nominal tables:

```rust
if view.form.recovery == UirCandidateRecovery::UnqualifiedName {
    if view.form.positional || view.form.named_parens || view.form.mixed_fields {
        return Candidate::Call;
    }
    return Candidate::Variable(name);
}
```

Import `UirCandidateRecovery`. At the start of `unqualified_call_candidate_name`:

```rust
if view.form.recovery == UirCandidateRecovery::UnqualifiedName {
    return (view.form.positional || view.form.named_parens || view.form.mixed_fields)
        .then_some(name);
}
```

Retain the existing nominal exclusions for `CandidateRecovery::None`.

- [ ] **Step 4: Update source-shape test assertions and run focused suites**

Change `assert_call` in `grammar/error_tests.rs` to assert `ErrorConstruct`, its name, and `UnqualifiedName`. Update the other grammar assertions from `ExprKind::Call` for lowercase source calls to `ErrorConstruct`, preserving argument assertions. In `astgen/tests.rs::astgen_lowers_borrow`, decode `error_construct_view(call_ref)` and assert its single field is the existing `Borrow` instruction.

Add to `sema/tests_error_inference.rs`:

```rust
#[test]
fn lowercase_candidate_calls_build_the_same_inferred_graph() {
    let src = "fn first() -> !int:\n\treturn second()\nfn second() -> !int:\n\treturn 1\n";
    let (uir, mut pool, parse_diags) = lower(src);
    assert!(parse_diags.is_empty(), "{parse_diags:?}");
    let mut sink = DiagSink::new();
    let mut context = CompilationContext::new();
    let sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        src,
        Path::new("<test>"),
        &mut context,
    );
    let sema = sema.prepare().expect("preparation");
    assert_eq!(direct_named_call_graph(&sema), [vec![1], vec![]]);
}
```

Run:

```bash
cargo test -p ryo-frontend grammar::error_tests -- --nocapture
cargo test -p ryo-frontend astgen::tests -- --nocapture
cargo test -p ryo-frontend sema::tests_errors -- --nocapture
cargo test -p ryo-frontend sema::tests_error_inference -- --nocapture
cargo test -p ryo-frontend sema::tests_borrows -- --nocapture
```

Expected: PASS, including undefined function/variable wording, named-arg diagnostics, lowercase rejected declarations, and inferred dependencies.

- [ ] **Step 5: Commit unified direct candidates**

```bash
git add ryo-frontend/src/grammar ryo-frontend/src/astgen/tests.rs ryo-frontend/src/sema
git commit -m "refactor: unify direct name candidates"
```

### Task 3: Unify qualified calls and preserve method/shadowing behavior

**Files:**
- Modify `ryo-frontend/src/grammar.rs`
- Modify `ryo-frontend/src/grammar/enum_tests.rs`
- Modify other grammar tests that assert lowercase `MethodCall`
- Modify `ryo-frontend/src/sema/expr/candidates.rs`
- Modify `ryo-frontend/src/sema/expr/variants.rs`
- Modify `ryo-frontend/src/sema/expr/methods.rs`
- Modify `ryo-frontend/src/sema/expr/walker/variant_tasks.rs`
- Modify `ryo-frontend/src/sema/expr/walker_tests.rs`

**Interfaces:**
- `Candidate::Method { direct_call_args: bool }` replaces the unit variant.
- `MethodCall` recovery sets the flag; ordinary nominal fallback clears it to preserve PR 1 behavior.
- Recursive and iterative method paths pass the flag to `analyze_qualified_method_candidate` and schedule immediate arguments accordingly.

- [ ] **Step 1: Update the method-shape test before implementation**

Replace the lowercase half of `field_access_and_method_call_unaffected` with:

```rust
let (ast, pool) = lex_and_parse("obj.field()\n").unwrap();
let e = expr_stmt(&ast, only_stmt(&ast));
let candidate = variant_construct(&ast, e);
assert_eq!(pool.str(candidate.enum_name.name), "obj");
assert_eq!(pool.str(candidate.variant.name), "field");
assert_eq!(candidate.recovery, CandidateRecovery::MethodCall);
```

Add a lowercase named-parens recovery test asserting one generic `NamedArgInParens`, `VariantConstruct`, and `MethodCall` metadata. Run both; expected: FAIL because the old AST is `MethodCall`.

- [ ] **Step 2: Make receiver shape casing-neutral**

Rename `postfix_head_enum` to `postfix_head_ident` and update its comments to describe a bare-identifier receiver-shape hint. Seed and refresh it with `bare_ident`. Keep bare unit `FieldAccess` and computed-receiver `MethodCall` unchanged.

In `PostfixOp::Method` folding, use `bare_ident(receiver, e)` for every bare receiver and promote all of them to `VariantConstruct`. Set `MethodCall` recovery for non-uppercase receivers and `None` otherwise. Computed receivers still call `method_call`.

For lowercase named/mixed args, emit the old generic named-argument diagnostic for every named occurrence and set `mixed_fields` for mixed input. Do not emit the uppercase mixed-payload message. Preserve existing uppercase handling and spans.

- [ ] **Step 3: Resolve qualified methods by recovery metadata**

Add `UirCandidateRecovery` handling at the start of `resolve_variant`:

```rust
match view.form.recovery {
    UirCandidateRecovery::MethodCall => {
        return Candidate::Method { direct_call_args: true };
    }
    UirCandidateRecovery::RejectedSyntax | UirCandidateRecovery::UnqualifiedName => {
        return Candidate::Recovery { analyze_args: false };
    }
    UirCandidateRecovery::None => {}
}
```

`UnqualifiedName` is invalid on a qualified candidate and must not acquire nominal meaning. Add this synthetic test to `sema/tests_enums.rs`:

```rust
#[test]
fn qualified_unqualified_recovery_cannot_construct_or_resolve_a_value() {
    let mut pool = InternPool::new();
    let object = pool.intern_str("obj");
    let member = pool.intern_str("field");
    let main = pool.intern_str("main");
    let mut builder = ryo_core::uir::UirBuilder::new();
    let candidate = builder.enum_lit(
        object,
        member,
        sp(),
        sp(),
        ryo_core::uir::UirVariantForm {
            positional: true,
            named_parens: false,
            mixed_fields: false,
            recovery: ryo_core::uir::UirCandidateRecovery::UnqualifiedName,
        },
        &[],
        sp(),
    );
    let statement = builder.unary(InstTag::ExprStmt, candidate, sp());
    builder.add_function(main, vec![], None, &[statement], sp());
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
    assert!(sink.into_diags().is_empty());
}
```

Change the enum to `Method { direct_call_args: bool }`. Existing fallback sites return `Method { direct_call_args: false }`.

Rename `analyze_uppercase_candidate` to `analyze_qualified_method_candidate` and add `direct_call_args: bool`. Use `context.call_arg()` for immediate args when true and `context.child()` when false, including recovery argument loops. Pass the flag to `analyze_method_values`.

Update `variants.rs` to destructure the flag and pass it through. Update `variant_tasks.rs` to schedule `Task::call_arg_node` for `Method { direct_call_args: true }` fields and `Task::nested` otherwise. Candidate `matches!` guards may remain unchanged.

- [ ] **Step 4: Add deep differential coverage and run suites**

Add to `DeepExpr::small_cases()`:

```rust
(
    "lowercase_method_borrow",
    "fn main():\n\tmut n = 1\n\tvalue = \"abc\".len(&n)\n".to_string(),
),
(
    "lowercase_enum_borrow_recovery",
    "enum color:\n\tred(v: int)\nfn main():\n\tmut n = 1\n\tvalue = color.red(&n)\n".to_string(),
),
(
    "lowercase_named_method_recovery",
    "fn main():\n\tvalue = obj.method(arg=1)\n".to_string(),
),
```

Run:

```bash
cargo test -p ryo-frontend grammar::enum_tests -- --nocapture
cargo test -p ryo-frontend sema::tests_enums -- --nocapture
cargo test -p ryo-frontend sema::tests_errors -- --nocapture
cargo test -p ryo-frontend sema::expr::walker_tests -- --nocapture
cargo test -p ryo-frontend sema::tests_borrows -- --nocapture
```

Expected: PASS with receiver-first argument order, lowercase enum/struct recovery, uppercase value methods, shadowing precedence, and direct/nested borrow behavior unchanged.

- [ ] **Step 5: Commit qualified candidates**

```bash
git add ryo-frontend/src/grammar ryo-frontend/src/sema
git commit -m "refactor: unify qualified expression candidates"
```

### Task 4: Preserve rejected lowercase brace and missing-parens recovery exactly

**Files:**
- Modify `ryo-frontend/src/grammar/enums.rs`
- Modify `ryo-frontend/src/grammar.rs`
- Modify `ryo-frontend/src/grammar/statements.rs`
- Modify `ryo-frontend/src/grammar/enum_tests.rs`
- Modify `ryo-frontend/src/sema/expr/candidates.rs`
- Modify `ryo-frontend/src/sema/tests_enums.rs`

**Interfaces:**
- Lowercase brace and missing-parens candidates carry `RejectedSyntax` and emit the legacy structured expected-found diagnostic at the original token span.
- `ParseState::function_statement_depth: Option<usize>` selects `<dedent>` inside a function and `end of input` at top level. The statement checkpoint stack owns cleanup on success and every recovery path.
- Uppercase recovered forms retain `CandidateRecovery::None`, E0126/E0127, and existing semantic payload analysis.

- [ ] **Step 1: Write exact failing recovery tests**

Replace `lowercase_brace_after_field_access_stays_an_error` with a test that expects `VariantConstruct`, `RejectedSyntax`, one `ExpectedFound` diagnostic, and this message at the `{` span:

```text
found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', something else, or '<dedent>'
```

Add a top-level equivalent expecting `end of input` instead of `<dedent>`. Add lowercase `obj.field 1` and `obj.field missing()` tests expecting the same structured message with `1` or `missing` and `RejectedSyntax`. Add a reset test with a function followed by a top-level rejected expression: the function error must use `<dedent>` and the top-level error must use `end of input`.

Add a Sema test using `fn main():\n\tx = obj.field{value=missing()}\n` and assert exactly one parse diagnostic and zero `UndefinedFunction`/`UndefinedVariable` cascades. Run the tests; expected: FAIL before recovery metadata and diagnostics exist.

- [ ] **Step 2: Add scoped function-body context**

In `ParseState`, add:

```rust
function_statement_depth: Option<usize>,
```

Initialize it to `None`. At the start of `function_def_parser`, set it only when absent:

```rust
if e.state().function_statement_depth.is_none() {
    let depth = e.state().recovery_checkpoints.len();
    e.state().function_statement_depth = Some(depth);
}
```

At the end of `finish_statement`, after the checkpoint pop:

```rust
if self
    .function_statement_depth
    .is_some_and(|depth| self.recovery_checkpoints.len() < depth)
{
    self.function_statement_depth = None;
}
```

This preserves the flag through nested statement checkpoints and clears it only when the outer function statement completes or recovers.

- [ ] **Step 3: Emit the legacy structured error only after successful recovery parsing**

In `grammar/enums.rs`, import `RichPattern` and `chumsky::util::MaybeRef`. Add:

```rust
fn unexpected_postfix_token<'a>(
    token: Token,
    span: SimpleSpan,
    in_function: bool,
) -> Rich<'a, Token, SimpleSpan, ParseDiag> {
    let mut expected = vec![
        RichPattern::Token(MaybeRef::Val(Token::LParen)),
        RichPattern::Token(MaybeRef::Val(Token::Dot)),
        RichPattern::Token(MaybeRef::Val(Token::LBracket)),
        RichPattern::Token(MaybeRef::Val(Token::Mul)),
        RichPattern::Token(MaybeRef::Val(Token::Div)),
        RichPattern::Token(MaybeRef::Val(Token::Percent)),
        RichPattern::Token(MaybeRef::Val(Token::Add)),
        RichPattern::Token(MaybeRef::Val(Token::Sub)),
        RichPattern::Token(MaybeRef::Val(Token::LtEq)),
        RichPattern::Token(MaybeRef::Val(Token::GtEq)),
        RichPattern::Token(MaybeRef::Val(Token::Lt)),
        RichPattern::Token(MaybeRef::Val(Token::Gt)),
        RichPattern::Token(MaybeRef::Val(Token::EqEq)),
        RichPattern::Token(MaybeRef::Val(Token::NotEq)),
        RichPattern::Token(MaybeRef::Val(Token::And)),
        RichPattern::Token(MaybeRef::Val(Token::Or)),
        RichPattern::SomethingElse,
    ];
    if in_function {
        expected.push(RichPattern::Token(MaybeRef::Val(Token::Dedent)));
    } else {
        expected.push(RichPattern::EndOfInput);
    }
    Rich::expected_found(expected, Some(MaybeRef::Val(token)), span)
}
```

Use `e.state().function_statement_depth.is_some()` at the call site. If trait-method resolution needs disambiguation, use `<Rich<'_, Token, SimpleSpan, ParseDiag> as chumsky::error::LabelError<'_, I, RichPattern<'_, Token>>>::expected_found` with the function's existing `I: ValueInput` lifetime parameters.

- [ ] **Step 4: Parse lowercase rejected forms into candidates with exact spans**

In `named_construct_op`, keep the receiver-shape gate but remove case selection. Capture `just(Token::LBrace).rewind()` with its span before the existing brace content. After content succeeds, emit `unexpected_postfix_token` for non-uppercase receivers and attach `RejectedSyntax`; uppercase receivers attach `None`. Preserve named and positional content order. Do not emit E0127 for lowercase rejected braces; uppercase positional braces retain it.

In `missing_args_op`, capture `any().rewind()` and its span before parsing the payload expression. Only after the payload succeeds, emit the same structured error for non-uppercase receivers and attach `RejectedSyntax`. Uppercase receivers keep E0126 and `None`. The `Token::Sub` exclusion remains unchanged.

Thread each op's recovery into `promote_ident_to_variant_construct`. Keep computed-receiver gates and `postfix_head_ident` refresh behavior unchanged.

- [ ] **Step 5: Run exact recovery and semantic suites**

Run:

```bash
cargo test -p ryo-frontend grammar::enum_tests -- --nocapture
cargo test -p ryo-frontend sema::tests_enums -- --nocapture
cargo test -p ryo-frontend grammar::recovery_tests -- --nocapture
cargo test -p ryo-frontend sema::expr::walker_tests -- --nocapture
```

Expected: exact legacy messages/spans/reasons, `RejectedSyntax` AST/UIR metadata, no semantic cascades, and unchanged uppercase E0126/E0127 recovery.

- [ ] **Step 6: Commit rejected-syntax compatibility**

```bash
git add ryo-frontend/src/grammar ryo-frontend/src/sema
git commit -m "fix: preserve rejected candidate recovery diagnostics"
```

### Task 5: Complete the expression behavior matrix, benchmarks, and verification

**Files:**
- Review all changed parser, AstGen, Sema, and test files
- Modify `docs/dev/guide_compiler.md` only if an existing statement is stale

**Interfaces:**
- Expression parser candidate selection has no ASCII-case-dependent node-kind branch.
- All existing and new behavior checks pass without changing public language rules.

- [ ] **Step 1: Audit casing and stale comments**

Run:

```bash
rg "type_name_ident|postfix_head_enum|uppercase-led|lowercase-led|is_ascii_uppercase" ryo-frontend/src/grammar ryo-core/src/ast ryo-core/src/uir
rg "Candidate::Method([^ {]|$)|analyze_uppercase_candidate" ryo-frontend/src/sema
```

Expected: no stale identifiers or comments. Remaining ASCII checks must be limited to declaration validation and explicitly documented legacy recovery attachment. `resolve_variant`/`resolve_error` must dispatch on recovery metadata rather than source case.

- [ ] **Step 2: Run focused and complete verification**

Run:

```bash
cargo test -p ryo-frontend grammar:: -- --nocapture
cargo test -p ryo-frontend astgen:: -- --nocapture
cargo test -p ryo-frontend sema::expr::walker_tests -- --nocapture
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
```

Expected: all commands exit 0. Run `cargo fmt --all` first if needed and rerun the complete set.

- [ ] **Step 3: Compare small and large parser benchmarks against `origin/main`**

Create a short-lived base worktree at `.worktrees/i297-parser-base` using `git worktree add ... origin/main`. Run on both base and this branch:

```bash
cargo bench -p ryo-frontend --bench frontend -- parse_snippet
cargo bench -p ryo-frontend --bench frontend -- parse_large
```

Record the timings and compare fixed setup and scaling on the same host. Remove the base worktree with `git worktree remove ...` and prune registrations. A double-digit regression requires a fix or an explicit evidence-backed decision. Also review CodSpeed on the PR.

- [ ] **Step 4: Inspect the final diff and run the required review gate**

Run:

```bash
git status --short
git diff --check
git diff --stat
coderabbit review --agent --fresh
```

Expected: only planned files and no whitespace errors. Verify every finding against current code, fix valid in-scope findings with regression tests, skip stale findings with a reason, and rerun Step 2 after fixes. Do not complete with a valid finding unresolved.

- [ ] **Step 5: Commit final compatibility and verification updates**

```bash
git add ryo-core ryo-frontend docs/dev/guide_compiler.md docs/superpowers/plans/2026_12_25_casing_neutral_expressions.md
git commit -m "test: verify casing neutral expression compatibility"
```

## Completion Boundary

PR 2 is complete when direct and qualified expression candidates no longer use case to select AST/UIR kinds, all four recovery states reject invalid semantic transitions, exact diagnostics and shadowing behavior pass, parser benchmarks have an evidence-backed result, and all standard/review gates pass. I-297 remains open for the separate match-pattern PR, which also owns durable migration documentation, final release/JIT/AOT checks, issue closure, and deletion of the temporary spec and plans.
