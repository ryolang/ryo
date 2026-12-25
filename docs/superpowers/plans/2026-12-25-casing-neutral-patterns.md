# Casing-Neutral Match Patterns Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking. This is a temporary artifact; delete it during the closure task.

**Goal:** Remove the remaining ASCII-case selection from match-pattern parsing while preserving every accepted/rejected program, diagnostic, recovery, and execution result, then close I-297.

**Architecture:** Reuse `PatternKind::Variant` for every unqualified pattern name and attach the existing AST `CandidateRecovery` metadata. Preserve lowercase diagnostics in the parser, then let AstGen map nested unqualified names to bindings and rejected whole-arm forms to wildcards. Do not change the UIR pattern representation, match wire, Sema, TIR, Flow, ownership, or runtime.

**Tech Stack:** Rust, Chumsky 0.13, existing AST/UIR arenas, grammar and AstGen tests, Cargo, release JIT/AOT execution.

## Global Constraints

- Preserve accepted and rejected source programs, diagnostic codes/messages/spans/order, shadowing, nominal fallback precedence, and JIT/AOT output.
- Keep PascalCase declaration checks and lowercase-construction rejection. Do not change the language specification or landing reference.
- Parser case checks may attach recovery metadata or preserve declaration-name diagnostics; they must not select AST/UIR candidate kinds.
- `UnqualifiedName` on a bare nested pattern recovers as a binding. `RejectedSyntax` cannot become a valid constructor during lowering or Sema.
- Do not add a unified unresolved-name IR or change the UIR match wire.
- No Flow, ownership, runtime, caching, parallelism, or optimization work.
- Remove I-297 only after the complete behavior matrix and standard/review gates pass.

## File Structure

- `ryo-core/src/ast/patterns.rs`: add recovery metadata to the existing variant pattern and builder.
- `ryo-frontend/src/grammar/match_.rs`: parse all unqualified names uniformly, emit legacy diagnostics, and preserve recovery.
- `ryo-frontend/src/grammar/match_tests.rs`: AST shape and exact diagnostic matrix.
- `ryo-frontend/src/astgen/match_.rs`: map recovery metadata to existing bind/wildcard lowering.
- `ryo-frontend/src/astgen/match_tests.rs`: UIR bind/wildcard recovery tests.
- `docs/dev/guide_compiler.md`: durable candidate-resolution architecture.
- `docs/dev/pattern_matching.md`: durable pattern parser/lowering contract.
- `docs/dev/architectural_fixes/pipeline_migration.md`: remove the completed I-297 dependency.
- `ISSUES.md`: remove I-297 through `scripts/issue.py` after verification.
- Tracked temporary artifacts to delete during closure: `docs/superpowers/specs/2026-12-23-casing-neutral-candidates-design.md`, `docs/superpowers/plans/2026-12-24-direct-call-argument-context.md`, `docs/superpowers/plans/2026_12_25_casing_neutral_expressions.md`, and this plan.

---

### Task 1: Add AST recovery metadata and casing-neutral pattern parsing

**Files:**
- Modify: `ryo-core/src/ast/patterns.rs:127-136,375-393`
- Modify: `ryo-frontend/src/grammar/match_.rs:39-40,279-355`
- Test: `ryo-frontend/src/grammar/match_tests.rs`

**Interfaces:**
- Consumes: `CandidateRecovery::{None, UnqualifiedName, RejectedSyntax}` from `ryo-core/src/ast/stmts.rs`.
- Produces: `PatternKind::Variant { enum_name, variant, args, recovery }` and `Ast::variant_pattern(enum_name, variant, args, recovery, span)`.

- [ ] **Step 1: Write the failing parser/AST tests**

Add these tests to `ryo-frontend/src/grammar/match_tests.rs`. The existing `match_expr`, `positional_elems`, `only_stmt`, `expr_stmt`, `lex_and_parse`, and `lex_and_parse_recovering` helpers are already available.

```rust
fn variant_recovery(ast: &Ast, pattern: PatternId) -> CandidateRecovery {
    match ast.pattern(pattern).kind {
        PatternKind::Variant { recovery, .. } => recovery,
        other => panic!("expected a variant candidate, got {other:?}"),
    }
}

#[test]
fn nested_unqualified_names_keep_binding_recovery() {
    let (ast, _pool) = lex_and_parse("match value:\n\t(a, b): a\n").unwrap();
    let (_, arms) = match_expr(&ast, expr_stmt(&ast, only_stmt(&ast)));
    let elements = positional_elems(&ast, ast.match_arms(arms)[0].pattern);
    assert_eq!(elements.len(), 2);
    for element in elements {
        assert_eq!(
            variant_recovery(&ast, element),
            CandidateRecovery::UnqualifiedName
        );
    }
}

#[test]
fn lowercase_whole_arm_keeps_diagnostic_and_recovery() {
    let (_ok, ast, errs, _pool) =
        lex_and_parse_recovering("match value:\n\tfoo: 1\n\t_: 0\n");
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    assert!(errs[0].to_string().contains("`foo` is not a pattern"));
    let (_, arms) = match_expr(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(
        variant_recovery(&ast, ast.match_arms(arms)[0].pattern),
        CandidateRecovery::UnqualifiedName
    );
}

#[test]
fn lowercase_payload_patterns_keep_legacy_diagnostics() {
    for (src, opener) in [
        ("match value:\n\tcircle(x): 1\n\t_: 0\n", '('),
        ("match value:\n\tcircle{radius=x}: 1\n\t_: 0\n", '{'),
    ] {
        let mut pool = InternPool::new();
        let (ast, diags) = crate::parse::parse_source(src, &mut pool).unwrap();
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(
            diags[0].message,
            format!("found '{opener}' expected '.', or ':'")
        );
        assert_eq!(diags[0].span.start, src.find(opener).unwrap());
        assert_eq!(diags[0].span.end, src.find(opener).unwrap() + 1);
        let (_, arms) = match_expr(&ast, expr_stmt(&ast, only_stmt(&ast)));
        assert_eq!(
            variant_recovery(&ast, ast.match_arms(arms)[0].pattern),
            CandidateRecovery::RejectedSyntax
        );
    }
}
```

Also assert `CandidateRecovery::None` for the qualified `Option.Some(v)` pattern in the existing `match_variants_and_wildcard_parse` test.

- [ ] **Step 2: Run the parser tests and verify RED**

Run:

```bash
cargo test -p ryo-frontend grammar::match_tests -- --nocapture
```

Expected: compilation fails because `PatternKind::Variant` has no `recovery` field.

- [ ] **Step 3: Add recovery to the AST variant**

In `ryo-core/src/ast/patterns.rs`, import `CandidateRecovery` through `super`, add `recovery: CandidateRecovery` to `PatternKind::Variant`, and change the builder to:

```rust
pub fn variant_pattern(
    &mut self,
    enum_name: Option<StringId>,
    variant: StringId,
    args: Option<PatternVariantArgs>,
    recovery: CandidateRecovery,
    span: Span,
) -> PatternId {
    self.push_pattern(
        PatternKind::Variant {
            enum_name,
            variant,
            args,
            recovery,
        },
        span,
    )
}
```

Document that recovery preserves legacy unqualified-name handling and that qualified patterns use `None`. In the existing `as_variant` helper in `grammar/match_tests.rs`, change the destructuring tail from `args,` to `args, ..` so the new field does not break unrelated tests.

- [ ] **Step 4: Parse unqualified names without an ASCII-kind gate**

Replace `use chumsky::input::ValueInput;` in `grammar/match_.rs` with:

```rust
use chumsky::{
    error::{LabelError, RichPattern},
    input::ValueInput,
    util::MaybeRef,
};
```

Keep `paren_args` and `brace_args` unchanged, but attach their opening token and full span:

```rust
let args = choice((
    paren_args.map_with(|args, e: &mut Mx<'a, '_, I>| {
        (args, Token::LParen, e.span())
    }),
    brace_args.map_with(|args, e: &mut Mx<'a, '_, I>| {
        (args, Token::LBrace, e.span())
    }),
))
.or_not();
```

Use this single variant parser for qualified and unqualified names:

```rust
let variant = choice((
    ident
        .then_ignore(just(Token::Dot))
        .then(ident)
        .map(|((enum_name, _), (variant, _))| (Some(enum_name), variant)),
    ident.map(|(name, _)| (None, name)),
))
.then(args)
.map_with(|((enum_name, variant), args), e: &mut Mx<'a, '_, I>| {
    let unqualified = enum_name.is_none()
        && !errors::is_uppercase_name(variant, &e.state().pool);
    let recovery = if !unqualified {
        CandidateRecovery::None
    } else if args.is_some() {
        CandidateRecovery::RejectedSyntax
    } else {
        CandidateRecovery::UnqualifiedName
    };
    if recovery == CandidateRecovery::RejectedSyntax {
        let (_, token, args_span) = args.as_ref().expect("rejected payload has args");
        let error = <Rich<'a, Token, SimpleSpan, ParseDiag> as LabelError<
            'a,
            I,
            RichPattern<'a, Token>,
        >>::expected_found(
            [
                RichPattern::Token(MaybeRef::Val(Token::Dot)),
                RichPattern::Token(MaybeRef::Val(Token::Colon)),
            ],
            Some(MaybeRef::Val(*token)),
            SimpleSpan::new(
                args_span.source,
                args_span.start..args_span.start + 1,
            ),
        );
        e.emit(error);
    }
    let span = crate::spans::cspan(e.span());
    e.state().variant_pattern(
        enum_name,
        variant,
        args.map(|(args, _, _)| args),
        recovery,
        span,
    )
});
```

Change the whole-arm validation from `PatternKind::Bind` to the recovered unqualified variant while keeping its existing message verbatim:

```rust
PatternKind::Variant {
    variant,
    recovery: CandidateRecovery::UnqualifiedName,
    ..
} => {
    let name = e.state().pool.str(variant).to_string();
    emitter.emit(Rich::custom(
        e.span(),
        ParseDiag::Message(format!(
            "`{name}` is not a pattern — did you mean a variant pattern like \
             `Some({name})`? (use `_` to match any value)"
        )),
    ));
}
```

Keep the hidden `Ok`/`Err` rejection and all other alternatives unchanged.

- [ ] **Step 5: Run parser tests and verify GREEN**

Run:

```bash
cargo test -p ryo-frontend grammar::match_tests -- --nocapture
```

Expected: all match grammar tests pass, including exact lowercase payload diagnostics and spans.

- [ ] **Step 6: Commit**

```bash
git add ryo-core/src/ast/patterns.rs ryo-frontend/src/grammar/match_.rs ryo-frontend/src/grammar/match_tests.rs
git commit -m "refactor: make match patterns casing-neutral"
```

---

### Task 2: Lower recovered pattern candidates to existing UIR paths

**Files:**
- Modify: `ryo-frontend/src/astgen/match_.rs:541-637`
- Test: `ryo-frontend/src/astgen/match_tests.rs`

**Interfaces:**
- Consumes: `PatternKind::Variant { recovery, .. }` from Task 1.
- Produces: unchanged `UirPatternView::{Anon, Variant, Wildcard}` and `UirFieldTarget::{Bind, Wildcard}`.

- [ ] **Step 1: Write failing AstGen tests**

Add:

```rust
#[test]
fn nested_unqualified_names_lower_to_bindings() {
    let (uir, pool, m) = only_match_view("match value:\n\t(a, b): a\n");
    let view = uir.match_view(m);
    let UirPatternView::Anon { fields } = &view.arms[0].pattern else {
        panic!("expected positional anonymous pattern");
    };
    let a = pool.find_str("a").unwrap();
    let b = pool.find_str("b").unwrap();
    assert!(fields.positional);
    assert_eq!(
        fields.fields().collect::<Vec<_>>(),
        [
            (0, UirFieldTarget::Bind(a)),
            (1, UirFieldTarget::Bind(b)),
        ]
    );
}

#[test]
fn rejected_unqualified_arms_lower_to_wildcards_without_cascades() {
    for src in [
        "match value:\n\tfoo: 1\n\t_: 0\n",
        "match value:\n\tcircle(x): 1\n\t_: 0\n",
        "match value:\n\tcircle{radius=x}: 1\n\t_: 0\n",
    ] {
        let mut pool = InternPool::new();
        let (ast, parse_diags) = crate::parse::parse_source(src, &mut pool).unwrap();
        assert_eq!(parse_diags.len(), 1, "unexpected diagnostics: {parse_diags:?}");
        let mut sink = DiagSink::new();
        let uir = generate(&ast, &mut pool, &mut sink);
        assert!(!sink.has_errors(), "unexpected AstGen errors: {sink:?}");
        let matches = match_insts(&uir);
        assert_eq!(matches.len(), 1);
        assert_eq!(uir.match_view(matches[0]).arms[0].pattern, UirPatternView::Wildcard);
    }
}
```

- [ ] **Step 2: Run AstGen tests and verify RED**

Run:

```bash
cargo test -p ryo-frontend astgen::match_tests -- --nocapture
```

Expected: the recovered names lower as variants or produce nested-pattern diagnostics instead of the expected bind/wildcard paths.

- [ ] **Step 3: Implement the recovery mapping**

At the start of the `PatternKind::Variant` arm in `lower_match_pattern`, recover every non-default whole-arm candidate as a wildcard and retain the existing default path unchanged:

```rust
ast::PatternKind::Variant {
    enum_name,
    variant,
    args,
    recovery,
} => {
    if *recovery != ast::CandidateRecovery::None {
        return OwnedPattern::Wildcard;
    }
    let (enum_name, variant) = (*enum_name, *variant);
    let args = args.map(|a| {
        let args = ast
            .variant_arg_list(a.list)
            .iter()
            .map(|arg| {
                let target = match arg.target {
                    ast::PatternVariantArgTarget::Wildcard => UirArgTarget::Wildcard,
                    ast::PatternVariantArgTarget::Bind(name) => UirArgTarget::Bind(name),
                };
                (arg.name, target)
            })
            .collect();
        OwnedVariantArgs {
            by_position: a.by_position,
            args,
        }
    });
    OwnedPattern::Variant {
        enum_name,
        variant,
        args,
    }
}
```

In the positional-element match, handle recovery before the existing nested-pattern rejection:

```rust
ast::PatternKind::Variant {
    variant,
    recovery: ast::CandidateRecovery::UnqualifiedName,
    args: None,
    ..
} => UirFieldTarget::Bind(variant),
ast::PatternKind::Variant {
    recovery: ast::CandidateRecovery::None,
    ..
} => {
    sink.emit(Diag::error(
        elem_pat.span,
        DiagCode::ParseError,
        "nested patterns in match arms are not yet supported",
    ));
    UirFieldTarget::Wildcard
}
ast::PatternKind::Variant { .. } => UirFieldTarget::Wildcard,
```

Do not add recovery to `OwnedPattern`, `UirPattern`, `UirPatternView`, or `match_extra`.

- [ ] **Step 4: Run AstGen and match Sema tests**

Run:

```bash
cargo test -p ryo-frontend astgen::match_tests -- --nocapture
cargo test -p ryo-frontend sema::tests_match -- --nocapture
cargo test -p ryo-frontend sema::tests_match_typing -- --nocapture
```

Expected: all tests pass without changing Sema.

- [ ] **Step 5: Commit**

```bash
git add ryo-frontend/src/astgen/match_.rs ryo-frontend/src/astgen/match_tests.rs
git commit -m "refactor: lower recovered match candidates"
```

---

### Task 3: Record the durable architecture

**Files:**
- Modify: `docs/dev/guide_compiler.md`
- Modify: `docs/dev/pattern_matching.md`
- Modify: `docs/dev/architectural_fixes/pipeline_migration.md:838-861`

**Interfaces:**
- Consumes: behavior from Tasks 1–2.
- Produces: self-contained contributor documentation without the old parser-gate description.

- [ ] **Step 1: Update durable documentation**

Add to `docs/dev/guide_compiler.md` near the UIR description:

```markdown
Expression and match candidates preserve source names and forms without using ASCII case to select an AST or UIR kind. Expression candidates carry recovery metadata into UIR. Match patterns carry it only in the AST: AstGen maps bare nested unqualified names to binding targets and rejected whole-arm candidates to wildcards, so the UIR match wire and Sema see only the existing variant, anonymous, and wildcard forms. Declaration casing checks and diagnostic casing suggestions remain independent of candidate representation.
```

Add to `docs/dev/pattern_matching.md` immediately after the pipeline table:

```markdown
Unqualified pattern names use `PatternKind::Variant` with AST-only recovery metadata rather than an ASCII-case parser gate. Nested unqualified names lower to `UirFieldTarget::Bind`; rejected whole-arm names and lowercase payload forms preserve their parser diagnostics and lower to wildcards. Qualified and valid unqualified variants retain the existing UIR encoding. No recovery tag is stored in the match wire.
```

Remove the completed I-297 item from the dependency list in `pipeline_migration.md` and renumber the remaining items sequentially from 1 through 8. Do not remove I-299 or later dependencies.

- [ ] **Step 2: Audit stale references**

Use the `Grep` tool with pattern `I-297|uppercase-led per|ASCII.*case|ascii_uppercase` over `ryo-frontend/src/grammar/match_.rs`, `docs`, `ryo-core/src/ast/patterns.rs`, and `ISSUES.md`.

Expected: only the temporary artifacts, the issue entry, and intentional declaration/diagnostic casing checks remain. The old match-pattern gate comment and code are gone. If a committed document still describes the old gate, update that sentence before continuing.

- [ ] **Step 3: Commit**

```bash
git add docs/dev/guide_compiler.md docs/dev/pattern_matching.md docs/dev/architectural_fixes/pipeline_migration.md
git commit -m "docs: record casing-neutral candidate resolution"
```

---

### Task 4: Verify, close I-297, and review the PR

**Files:**
- Verify all changes from Tasks 1–3.
- Modify: `ISSUES.md` through `scripts/issue.py` after verification.
- Delete: the four tracked temporary artifacts listed under File Structure after verification.

**Interfaces:**
- Consumes: the completed implementation and durable documentation.
- Produces: a closed issue, deleted temporary artifacts, and evidence suitable for final review and merge.

- [ ] **Step 1: Run focused and full checks**

Run:

```bash
cargo test -p ryo-frontend grammar::match_tests -- --nocapture
cargo test -p ryo-frontend astgen::match_tests -- --nocapture
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 RUSTFLAGS=-Dwarnings cargo clippy --workspace --all-targets
cargo fmt --all --check
./scripts/check_file_length.sh
git diff --check
```

Expected: every command exits zero.

- [ ] **Step 2: Run release ownership and JIT/AOT checks**

Run:

```bash
cargo test --release -p ryo-frontend ownership::
cargo build --release
./target/release/ryo run examples/hello.ryo
(cd target/tmp && ../../target/release/ryo build ../../examples/hello.ryo && ./hello)
```

Expected: ownership tests pass; both execution modes print `Hello, World!`.

Remove the generated `target/tmp/hello` binary afterward.

- [ ] **Step 3: Check benchmark impact**

Run:

```bash
cargo bench -p ryo-frontend -- parse_large
cargo bench -p ryo-frontend -- sema_large
```

Expected: no double-digit regression against the pre-change local measurements. CodSpeed remains the authoritative compile-time gate; do not merge while it is red.

- [ ] **Step 4: Delete I-297 and temporary artifacts**

Run:

```bash
uv run scripts/issue.py delete I-297 --yes
git rm docs/superpowers/specs/2026-12-23-casing-neutral-candidates-design.md \
  docs/superpowers/plans/2026-12-24-direct-call-argument-context.md \
  docs/superpowers/plans/2026_12_25_casing_neutral_expressions.md \
  docs/superpowers/plans/2026-12-25-casing-neutral-patterns.md
git add ISSUES.md
git commit -m "docs: close casing-neutral migration"
```

Use the `Grep` tool to confirm no `I-297` reference remains in committed files. Do not reuse the retired issue number.

- [ ] **Step 5: Run the required fresh review**

Stage any new source files, then run:

```bash
coderabbit review --agent --fresh
```

Verify each finding against current code. Fix valid issues with regression tests, skip stale or out-of-scope findings with a brief reason, and rerun the standard checks after fixes.

- [ ] **Step 6: Inspect the final diff and push**

Run:

```bash
cargo fmt --all --check
./scripts/check_file_length.sh
git diff --check
git status --short --branch
git log --oneline origin/main..HEAD
git diff --check origin/main...HEAD
git push -u origin feat/i297-casing-neutral-patterns
```

Expected: only the intended parser/AST/AstGen, tests, durable docs, issue deletion, and temporary-artifact deletions remain. Create the PR and require GitHub tests, CodeRabbit, and CodSpeed to pass before merge.
