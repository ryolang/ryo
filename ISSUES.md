# Known Issues

Compiler issues identified during source review. Each entry is independently actionable; severity reflects impact on correctness, future feature work, or code health — not user impact today (the compiler is pre-alpha).

Resolved entries are **removed** from this file. Language-visible decisions behind a resolution are recorded in `docs/specification.md`; for anything else, look at `git log` (or this file's history) for the removed entry. `I-xxx` references in code comments may point to removed entries.

---

## Severity Legend

- 🔴 **Blocking** — prevents implementing roadmap features as currently designed.
- 🟡 **Correctness/Hygiene** — silent bug or invariant gap; works today, will bite later.
- 🟢 **Cleanup** — code health, ergonomics, minor.

**Area** names the single component where the fix primarily lands (cross-cutting entries pick the most-represented one): frontend-lexer, frontend-parser, sema, ownership, codegen, runtime, linker-toolchain, driver-cli, core-ir, docs-spec, ci-benchmarks, tooling.

---

### I-011 — Manual error enum where `thiserror` would suffice

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** `ryo-core/src/errors.rs` (33 lines)
**Summary:** Hand-rolled `enum CompilerError` with manual `Display` and `From<io::Error>` impls. `thiserror` would cut ~20 lines and make variants more uniform.
**Resolution:** Add `thiserror`, derive `Error` and `Display`, drop the hand-written impls.

---

### I-018 — `TypeId` is a newtype, not a typed enum

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** `ryo-core/src/types.rs` (`TypeId`)
**Summary:** The UIR/TIR pipeline redesign originally called for `TypeId` to become an `enum { Void = 0, Bool = 1, ..., Error = 4, Dynamic(NonZeroU32) }` so primitive matches are exhaustive at compile time and the `pool.int()` accessor disappears. The design allowed a fallback to a plain `Copy` newtype if the enum encoding fights the borrow checker, which is what we shipped. Cost: the `TypeKind::AnonStruct` arm we added in `cranelift_type_for` and a couple of sema sites are not statically guaranteed to be covered when a new primitive lands.
**Resolution:** Re-attempt the enum encoding using `repr(u32)` + `Dynamic(NonZeroU32)` once the borrow-checker pain points (mostly around `pool.kind` returning a value that contains a `TypeId`) are characterised. Low priority — the matches we have today still go through `TypeKind`, which *is* exhaustive, so the gap is small.

---

### I-021 — `bool` lowered as `types::I8` will mis-ABI across FFI boundaries

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** `ryo-backend/src/codegen/mod.rs` (`cranelift_type_for`)
**Summary:** `TypeKind::Bool` maps to Cranelift `I8`. Fine for internal logic, but C ABIs typically pass `_Bool` zero/sign-extended to a full register (often i32 on SysV, register-width on Win64). Passing or returning our raw `I8` across an FFI call would leave the upper bits undefined from the callee's perspective.
**Resolution:** When FFI lands, insert explicit `uext` (zero-extension) on bool arguments at call sites and `ireduce` on bool returns, per the target ABI. Decide at the FFI design stage whether `bool` keeps its `I8` storage type and only widens at the boundary, or becomes register-width throughout. Latent until FFI exists.

---

### I-024 — Single `float` type, no `float32` / `float64` distinction

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** `ryo-core/src/types.rs` (`Tag::Float`, `TypeKind::Float`), `ryo-backend/src/codegen/mod.rs` (`cranelift_type_for`)
**Summary:** M7 ships one float type (`float`), lowered to Cranelift `F64`. Matches today's `int` (one width, machine-word). Users who need 32-bit floats for memory, GPU work, or C interop have no surface syntax to ask for one.
**Resolution:** Add `Tag::Float32` alongside the existing `Tag::Float` (which becomes `Float64` semantically), expose `: float32` / `: float64` annotations, and pick one as the default for unannotated `1.5`-style literals. Coordinate with the broader numeric-tower design (sized integers, `usize` / `isize`) so the widening story is consistent across types.

---

### I-025 — No implicit `int` ↔ `float` promotion or conversion functions

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** `ryo-frontend/src/sema/expr/mod.rs` (`check_binary_op` mixed-type branch)
**Summary:** `1 + 2.0` is a hard `TypeMismatch` error; users must spell every conversion explicitly, but there are no conversion intrinsics yet either — `int(x)` and `float(x)` don't exist. The result is that mixed numeric arithmetic is currently *unspellable*. Acceptable today (no programs need it), but blocks any real numeric workload.
**Resolution:** Land conversion intrinsics first (`int(float) -> int`, `float(int) -> float`, with Cranelift `fcvt_to_sint_sat` / `fcvt_from_sint`). At that point introduce limited widening (e.g. `int + float -> float` only when the int is a literal, Swift stance). Document.

---

### I-026 — Float modulo (`%` on `float`) rejected

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** `ryo-frontend/src/sema/expr/mod.rs` (`check_binary_op` is_modulo branch)
**Summary:** `1.0 % 2.0` produces `"modulo operator '%' not supported for type 'float'"`. The plan deferred this because `fmod` has surprising semantics on negatives and on NaN, and there is no concrete user demand yet.
**Resolution:** When a real use case appears, decide between `libm::fmod` (C / IEEE remainder semantics) and a `frem`-style "sign of dividend" lowering, then add a `TirTag::FMod` and route `% on float` through it in sema. Document the chosen semantics in `docs/specification.md` before implementing.

---

### I-029 — AST loses `Eq` because `Literal::Float` carries an `f64`

**Severity:** Correctness / Hygiene
**Area:** frontend-parser

**Files:** `ryo-core/src/ast.rs` (`Literal` :366, `Expr` :293, `ExprKind` :305, `Ast` :565), `ryo-core/src/ast/stmts.rs` (`Stmt` :23, `StmtKind` :33, `VarDecl` :113, `FunctionDef` :220) — the old `Expression`/`Statement`/`Program` names are now `Expr`/`Stmt`/`Ast`
**Summary:** `Literal::Float(f64)` cannot derive `Eq` (NaN ≠ NaN), and `Eq` derivation propagates up the containment chain, so every AST struct that transitively holds a `Literal` had to drop the `Eq` derive. No consumer hashes or `Eq`-compares AST nodes today, so the change is currently invisible.
**Resolution:** If a future pass needs `HashMap<Expression, _>` or similar, introduce a `FloatBits(u64)` newtype that derives `Eq + Hash` on the bit pattern and *also* implements `PartialEq` with IEEE semantics. Wrap `f64` inside `Literal::Float` with it. Until then, leave the derives off.

---

### I-032 — IfStmt is statement-only, no expression-level conditional

**Severity:** Correctness / Hygiene
**Area:** frontend-parser

**Files:** `ryo-core/src/ast.rs`, `ryo-frontend/src/grammar.rs`, `ryo-frontend/src/sema/`, `ryo-backend/src/codegen/`
**Summary:** `if`/`elif`/`else` is a statement (`StmtKind::IfStmt`), not an expression. There is no way to write `x = if cond: a else: b` (ternary/conditional expression). The spec envisions `if` as an expression in certain contexts. Current codegen emits void for IfStmt and uses no phi-merge for values across branches.
**Resolution:** Add `ExprKind::IfExpr` when the spec finalizes expression-if syntax. Codegen would use block params (like BoolAnd/BoolOr already do) to merge values at the join point. Watch codegen's value memoizer here: a Cranelift `Value` materialized in one block cannot be re-read from a block it does not dominate, so the memoized repr must be anchored to (or re-materialized at) the merge point.

---

### I-037 — Panic/Assert mechanism lacks `#file` / `#line` intrinsic expansion

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** `ryo-frontend/src/sema/builtins.rs`, `ryo-backend/src/codegen/expr/mod.rs` (`emit_call_slot`'s `__ryo_panic` arm)
**Summary:** The `panic` implementation bakes the source location (line, column) directly into a unique formatted string literal per call site at compile time. If a user asserts in ten places, the binary interns ten distinct copies of the assertion string format.
**Resolution:** Add macro-style `#file` and `#line` intrinsics or special UIR nodes (e.g. `InstTag::FileLoc`) to sema/codegen. `__ryo_panic` can then take `line` and `col` as integer arguments and construct the format string dynamically via `libc` functions or standard runtime printing, sharing the user's message string across sites.

---

### I-038 — Assert checks cannot be stripped in Release mode

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** `ryo-frontend/src/sema/`, `ryo-backend/src/codegen/`
**Summary:** Ryo has no mechanism to strip `assert` checks in `--release` configurations. The condition evaluates and branches at runtime unconditionally.
**Resolution:** Introduce a compilation mode flag (`--release` vs `--debug`) and strip `assert` AST/UIR nodes during semantic analysis when building for release. Provide a `precondition` or `fatal` variant that explicitly ignores the release flag for mandatory bounds checks.

---

### I-039 — `panic` provides no stack unwinding or stack traces

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** `ryo-backend/src/codegen/expr/mod.rs` (`emit_call_slot`'s `__ryo_panic` call emission :911-930)
**Summary:** A panic terminates execution instantly (`exit(101)`) and prints only the line/col of the `panic()` or `assert()` call site. If a shared utility function calls `panic`, the user gets no traceback to the caller.
**Resolution:** Add DWARF debug info generation to Cranelift (`.debug_line`, `.debug_info`, `.debug_frame`). Implement a simple stack walker in the runtime (e.g., `backtrace` from `libc` or via DWARF frame unwinding) to print the call stack inside `__ryo_panic`.
**Note:** DWARF emission is the shared prerequisite. Once it lands, interactive debugging via DAP ([Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/)) comes nearly for free — lldb already speaks DAP, so VS Code / JetBrains attach without Ryo-specific work. The stack-trace feature in `__ryo_panic` is additive runtime work on top of that same DWARF foundation.

---

### I-040 — `for-range` arity: only 2-arg form supported

**Severity:** Correctness / Hygiene
**Area:** frontend-parser

**Files:** `ryo-frontend/src/grammar/statements.rs` (for-range statement parser :368)
**Summary:** Python allows `range(stop)` (implied start=0) and `range(start, stop, step)`. Ryo's parser strictly enforces `range(start, end)` (exactly 2 arguments). This is documented v0.1 behaviour. Users coming from Python will inevitably try `for i in range(10):` and receive a generic arity error.
**Resolution:** Consider supporting `range(end)` as sugar for `range(0, end)` in a future milestone. The 3-arg `range(start, end, step)` form requires a more complex increment block in codegen. Both are additive and non-breaking.

---

### I-041 — `range` is a syntactic hack, not a function

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** `ryo-frontend/src/builtins.rs`, `ryo-frontend/src/sema/`
**Summary:** `range(0, 5)` is hardcoded as a reserved keyword in semantic analysis rather than a standard library function. If a generic `for element in collection:` loop is implemented in the future, the `range` hardcoding will need to be removed in favor of a true `RangeIterator` protocol.
**Resolution:** Defer until Structs, Generics, and Iterator Interfaces are formally designed and implemented. Once they exist, remove the specific `range` semantic checks and transition it to a standard library function.

---

### I-042 — For loop codegen needs to be desugared into while loops

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** `ryo-backend/src/codegen/control.rs` (for-range loop emission — `term_for` :1220 / `term_for_test` :1247, the Flow-based successors of the removed `generate_for_range`)
**Summary:** Currently, `for-range` loops have bespoke code generation that manually emits basic blocks, jump instructions, and raw counter increments. When general iterators are added, loops should be desugared during the AST-to-UIR phase into standard `while` loops that call `.next()`.
**Resolution:** Once iterators land, desugar `for` during AST-to-UIR lowering into standard `while` loops that call `.next()`, and remove the bespoke lowering from `term_for` / `term_for_test`.

---

### I-076 — `str` ABI is hardcoded to 64-bit layout

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** `ryo-backend/src/codegen/mod.rs` (`STR_SLOT_SIZE` :74, `PROMO_SLOT_SIZE` :79 — the old `VIEW_SLOT_SIZE`/`OFF_PTR`/`OFF_LEN` consts are gone), `ryo-backend/src/codegen/expr/mod.rs` (`emit_str_literal_fat` `types::I64` len/cap :891-894), `runtime/src/lib.rs` (`RyoStrFat`)
**Summary:** Every str stack slot hardcodes 24 bytes / align 3 / offsets 0,8,16 (consts at `codegen/mod.rs:72-79`), and `len`/`cap` are hardcoded `types::I64` (`codegen/expr/mod.rs:891-894`) while `ptr` is pointer-sized. On a 32-bit target, caller and callee layouts silently mismatch.
**Gate:** Keep the current supported-target behavior until codegen and runtime agree on the target-specific layout. Do not advertise a new pointer-width target until cross-target ABI checks cover generated calls and runtime storage. Any change to the language-visible `str`/`bytes` representation or FFI contract needs explicit human approval.

**References:** [Zig language reference, C interoperability](https://ziglang.org/documentation/master/#C) requires C header translation to use the same target triple and C flags as the final build to avoid subtle ABI mismatches; Ryo must likewise keep Cranelift's target layout and the Rust runtime's `RyoStrFat` layout in agreement.

**Resolution:** Centralize the fat-pointer layout in one place (offsets and size computed from `module.target_config().pointer_type()`) and mirror it in the runtime. Add target-layout checks that validate both emitted code and the runtime storage contract, not object emission alone. Prerequisite for any 32-bit target; interacts with I-021 (bool FFI width) when FFI lands.

**Architecture:** I-293 owns the target layout context and physical ABI lowering. Implement this fat-layout correction through that boundary and the typed runtime contracts in I-289. Keep this issue open until generated calls and runtime storage pass the target-layout checks.

---

### I-092 — Sema per-call allocation churn

**Severity:** Cleanup
**Area:** sema

**Files:** `ryo-frontend/src/sema/call.rs:116-150`
**Summary:** `prepare_call` collects `callee_modes` and clones `sig.params`, while call analysis builds `modes` and `arg_tirs` vectors per call.
**Resolution:** Borrow parameter modes and signature types where the call-plan representation permits, and avoid per-call vector construction that is not required by the typed call wire.
**Update (2026-11-20):** `FuncCtx.inst_map` is now allocated at each body's exact instruction count and indexed through `UirBodyMap`'s dense local slots; the former program-wide allocation item is resolved. Method dispatch also compares pre-interned `StringId`s before string materialization. Only the call-site allocation item remains open.

---

### I-097 — Embedded runtime archive is ~6 MB

**Severity:** Cleanup
**Area:** linker-toolchain

**Files:** `ryo-backend/src/runtime_lib.rs` (:5), `runtime/` (build profile)
**Summary:** `include_bytes!` bakes the full staticlib into the compiler binary. The archive has been `no_std` since the runtime migration (std, and the `_Unwind_*` link wart with it, is gone), but it still bundles all of core's precompiled objects, which is what keeps it large. Measured 2026-08-24 (aarch64-apple-darwin): 6.06 MB debug / 5.81 MB release.
**Resolution:** Build the embedded archive with a slim profile (`opt-level="z"`, strip, LTO — the build scripts control that invocation). The `no_std` migration already landed and did not shrink the archive on its own.

---

### I-111 — Lexer token boilerplate is four touch points per variant

**Severity:** Cleanup
**Area:** frontend-lexer

**Files:** `ryo-frontend/src/lexer.rs` (`RawToken` :176-300, `Token` :30-103, `intern_token` :392-495, `Display` :105-170)
**Summary:** Adding a token means editing `RawToken`, `Token`, the giant manual `intern_token` match, and `Display` (plus the parser downstream) — ~45 non-payload variants of pure boilerplate.
**Resolution:** Generate the quadruple from a single macro table (variant name, logos pattern, payload kind).

---

### I-128 — Pass entry points far exceed the R7 size discipline

**Severity:** Cleanup
**Area:** ownership

**Files:** measured by brace-depth scan, tests excluded — worst offenders (refs refreshed 2026-10-19, post-M12 split): `ryo-frontend/src/ownership/walk.rs` `analyze_assign` :738 (~144 raw / 107 code lines); `ryo-frontend/src/ownership/walk/cascades.rs` `analyze_if_cascade` :83 (~286 raw / 233 code — successor of the old `analyze_if_stmt`); `ryo-frontend/src/ownership/mod.rs` `analyze_function` :691 (~625 raw); `ryo-frontend/src/sema/stmt.rs` `analyze_stmt` :14 (360 code lines — at the ratchet); `ryo-frontend/src/sema/expr/mod.rs` `analyze_expr_allow_never` :102 (~395 raw), `check_binary_op` :1310; `ryo-frontend/src/sema/builtins.rs` `emit_builtin_call` :10 (~225); `ryo-frontend/src/sema/call.rs` `check_call` :12 (~220); `ryo-backend/src/codegen/expr/mod.rs` `eval_inst` :35, `eval_inst_fat_slot` `expr/fat_slot.rs:19`, `eval_inst_view` :728, `emit_call` :900; `ryo-backend/src/codegen/control.rs` `emit_flow_body` :91; `ryo-backend/src/codegen/mod.rs` `compile_function` :890 (~445 raw); `ryo-frontend/src/grammar.rs` `expression_parser` :517; `ryo-core/src/uir/dump.rs` `write_inst` :72 and the same pattern in `ryo-core/src/tir/dump.rs` :53
**Summary:** R7 targets functions under 50 lines so a human reviewer can hold each one in their head. Sixteen functions sit between ~150 and ~410 lines, almost all of them giant per-tag dispatch `match`es in the hottest passes. These are the files every milestone touches; review cost and merge-conflict surface scale with their length. (Distinct from the since-resolved per-function CLIF-render cost problem, which tracked a *content* problem inside one of these functions, not size.)
**Resolution:** Split the entry points into one helper per tag/arm family (`lower_match_expr`-style naming per R7), keeping the dispatch match as a thin table. Do it opportunistically when a function is next touched for a feature — starting with `analyze_function` and `analyze_stmt`, the two worst — rather than as one big-bang refactor. `clippy::too_many_lines` is denied workspace-wide with `too-many-lines-threshold = 360` as a ratchet; lower the threshold towards 50 as functions split.
**Update (2026-10-09, Milestone 11):** Ahead of the enum codegen work the aggregate machinery moved out of the two ratchet-saturated codegen files into per-domain homes — `structs.rs`, `frees.rs`, `str_ops.rs`, and a new `enums.rs` — and the enum arms emit through per-variant helpers. The frontend giants listed above are untouched; entry stays open.

---

### I-147 — `emit_builtin_call` allocates mode Vecs per builtin call

**Severity:** Cleanup
**Area:** sema

**Files:** `ryo-frontend/src/sema/builtins.rs` (:22)
**Summary:** Every `print`/`panic`/`assert`/conversion call site builds `vec![ParamMode::Borrow; arg_tirs.len()]` and clones it — two allocations per builtin call though builtin arities and modes are statically known. Adjacent to I-092(b), which covers `check_call` but not the builtin path.
**Resolution:** Static per-builtin mode tables; only `str_push` needs a non-uniform one.

---

### I-148 — Per-argument callee-name string lookups in the ownership pass

**Severity:** Cleanup
**Area:** ownership

**Files:** `ryo-frontend/src/ownership/walk.rs` (`is_borrowed_scalar_param` call :1031, `view_borrow_params` call :1117), `ryo-frontend/src/builtins.rs` (:128-148), `ryo-backend/src/codegen/frees.rs` (`provably_inline_producer`)
**Summary:** `is_borrowed_scalar_param` runs `pool.str(name_id)` plus two linear `&'static str` table scans *per argument of every call*, though the result depends only on the callee; `view_borrow_params` repeats it per borrow-mode Call arg. Same string-compare class as the resolved builtin-name-interning issue, but the per-arg (not per-call) repetition is a new facet.
**Resolution:** Hoist the lookup out of the arg loop (once per Call inst); the longer-term fix is the cached-`StringId` builtin-name table the resolved interning work established.

---

### I-149 — Lexer allocates a `String` per escape-free string literal

**Severity:** Cleanup
**Area:** frontend-lexer

**Files:** `ryo-frontend/src/lexer.rs` (`unescape` :425-491, called at :542)
**Summary:** Every string literal gets an owned `String` from `unescape` even when it contains no escapes — the common case. Per string literal.
**Resolution:** Fast-path with `memchr(b'\\')` (or a byte scan) returning `Cow::Borrowed(inner)` when no escape is present; build the owned string only on the escape path.

---

### I-152 — Parser builds a throwaway `Vec` per call/params node before the arena copy

**Severity:** Cleanup
**Area:** frontend-parser

**Files:** `ryo-frontend/src/grammar.rs` (:577 — call args, :255 — method args), `ryo-frontend/src/grammar/statements.rs` (:888 — params, :547 — elif branches)
**Summary:** Call args, method args, params, and elif branches are `collect::<Vec<_>>()`ed into a temporary, copied into the AST side arena by the builder, then dropped — a double buffer per node. Partly inherent to chumsky's `IterParser`; impact is small next to the win the arena already delivered.
**Resolution:** A custom collector writing straight into the arena (chumsky 0.12 collects via `FromIterator`, so an arena-append adapter is feasible), or accept as-is. Measure before bothering.
**Update (2026-10-09, Milestone 11):** Enum variant-construct args (`ryo-frontend/src/grammar/enums.rs`) push straight into the AST side arenas as parsed — no intermediate `Vec`. The call/method-arg and params sites listed above still collect; entry stays open.

---

### I-153 — `expect_used` audit before promoting to deny

**Severity:** Cleanup
**Area:** ownership

**Files:** the `cargo clippy --all-targets -- -W clippy::expect_used` hit list (`ryo-frontend/src/ownership/`, `ryo-core/src/ast.rs`, `ryo-core/src/types.rs`, `ryo-core/src/uir.rs`, `ryo-core/src/tir.rs` are the dense ones)
**Summary:** `expect_used` is the one panic-family lint still at `allow` in `[workspace.lints.clippy]` (`panic`/`todo`/`unimplemented`/`unwrap_used` are denied). 70 sites fire at last count, 56 of them outside `ryo/tests/`; many are deliberate arena-boundary guards (`from_index`, side-arena overflow checks) — legitimate invariant enforcement, not laziness.
**Resolution:** Classify each site as keep-with-message (genuine internal invariant) vs convert-to-diagnostic (reachable from user input), then consider promoting `expect_used` to `deny`.

---

### I-154 — No way to name infinity (or NaN) in Ryo source

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** `ryo-frontend/src/lexer.rs` (`RawToken::Float` regex, cf. I-027), `ryo-frontend/src/builtins.rs`, `ryo-frontend/src/sema/`, `docs/specification.md`
**Summary:** There is no source-level spelling for IEEE infinity or NaN. The float literal grammar (`[0-9]+\.[0-9]+`, I-027) cannot express either — infinity has no decimal spelling, and the grammar has no exponent notation. IEEE edge cases are reachable at runtime (`1.0 / 0.0` yields `+inf`, see `examples/float_zero_div.ryo`) but can only be *detected* indirectly via identities like `x > 0.0 and x * 2.0 == x`, which is opaque and fragile. Almost no language spells infinity as a literal (Rust, Go, Python, C all use named constants), so this is a naming gap, not a grammar gap.
**Resolution:** Add `inf` as a predefined name that sema resolves to `FloatLit(f64::INFINITY.to_bits())` — same mechanism as the other builtins, no new literal grammar. Decide `nan` deliberately rather than by default: a `nan` constant makes `nan == nan` false in surface syntax, which is a real footgun; consider whether `x != x` suffices for NaN detection instead. This is a language design change — it requires explicit spec approval and a paragraph in the specification's literals/constants section before implementation. (Deep review 2026-09-29, deferred by owner: the seam is `sema/expr/mod.rs`'s `InstTag::Var` arm — check an unbound `inf` in the `scope.lookup` miss branch and emit `float_const`, ~6 lines; `inf`/`nan` already lex as plain identifiers, so no lexer/parser change, and shadowing falls out naturally since locals resolve first. Zero identifier collisions in examples/benchmarks. Natural sibling: M13.7 literal completeness. When done, simplify `examples/float_zero_div.ryo`'s IEEE-identity workaround.)

---

### I-164 — Guard-elision extensions deferred from the value-range work

**Severity:** Cleanup
**Area:** codegen

**Files:** `ryo-backend/src/codegen/arith.rs` (checked-op helpers, `emit_div_guard` :166), `ryo-backend/src/codegen/control.rs` (if/while emission)
**Summary:** The value-range fact map behind the landed overflow-guard elision (commit `d6aee06`) deliberately scopes to guards on `+`/`-`/`*`/unary `-` seeded from bare `var <cmp> const` conditions. Four cheap extensions were identified during that work and deferred, each independent and small once the fact map exists: (a) div/mod zero-guard elision — when the divisor's range excludes 0, the `emit_div_guard` branch is provably unreachable; (b) `BoolAnd`/`BoolOr` decomposition — `x > 0 && y > 0` can seed both sides on the true path (De Morgan on the false path); (c) `VarDecl` constant seeding — `x = 5` records a point fact, useful once real programs (not just fib) are the yardstick; (d) loop-exit facts — a `while` condition's false path holds at the exit block, but only for condition variables never reassigned in the body.
**Resolution:** Revisit when benchmark headroom justifies it — note that the fibonacci checkpoint (2026-08-26, `benchmarks/fibonacci/README.md`) showed the landed elision produced no walltime change on out-of-order hardware, so these extensions are expected to be equally cheap-but-invisible there; their value is on in-order/constrained targets. Each item follows the same discipline as the landed elision work: boundary-value pinning tests per elision class, since a wrong elision silently drops a mandated trap.

---

### I-165 — Surviving overflow guards lower to unfused `cset`+`tst`+`b.ne`; needs upstream Cranelift flag-forwarding

**Severity:** Cleanup
**Area:** codegen

**Files:** upstream Cranelift (`cranelift/codegen` aarch64 + x64 lowering of `*_overflow` flag results feeding `brif`/`trapnz`); Ryo side already emits the fusible shape (`ryo-backend/src/codegen/arith.rs` checked-op helpers)
**Summary:** Ryo's spec §18 checked arithmetic emits an overflow guard per integer `+`/`-`/`*`. Each guard lowers on aarch64 to `adds` + `cset xN, vs` + `tst wN, #0xff` + `b.ne` — three extra instructions where Swift/LLVM emit the fused `adds` + `b.vs`. In `benchmarks/collatz` this costs +6 instructions per loop iteration (three checked ops), the largest share of the residual ~1.3x gap to equally-checked Swift (disassembly breakdown, 2026-09-22, in that README). Re-scoped 2026-09-22: an earlier revision of this entry blamed Ryo's CLIF shape (flag materialized into an SSA bool, branch separated from the op) and pointed at branch-to-trap folding. A controlled experiment (minimal CLIF compiled with the pinned Cranelift 0.135.2, aarch64) disproved that: Ryo already emits `brif` directly on the `sadd_overflow` flag result with no intermediate bool, and even a raw `trapnz` on the flag result still lowers to `adds` + `cset` + `tst` + `b.ne` + `udf`. Cranelift's aarch64 backend materializes the overflow flag into a register inside the `*_overflow` lowering itself and has no flag-forwarding into any branch, trap or otherwise. x86-64 has the same shape (`seto` + `test` + `jne` instead of a single `jo`). Re-verified 2026-09-29 on Cranelift 0.136.1 (disassembly diff of `benchmarks/collatz` and `benchmarks/fibonacci` across the bump): upstream PRs #14228 (opportunistic value defs) and #14254 landed exactly this flag-forwarding, but only for `uadd_overflow`, `umul_overflow`, and `smul_overflow`. Ryo's `*` guards now fuse (the collatz `3*n+1` guard dropped its `cset`+`tst`, going from `smulh`+`cmp`+`cset`+`tst`+`b.ne` to `smulh`+`cmp`+`b.ne`); `sadd_overflow`/`ssub_overflow` still lower unfused (`adds`/`subs` + `cset` + `tst` + `b.ne`), so `+`/`-` guards keep the +3-instruction sequence.
**Resolution:** Upstream Cranelift work: extend the opportunistic-def flag-forwarding from `uadd_overflow`/`smul_overflow` to `sadd_overflow`/`ssub_overflow` so the backend can emit a single flags-conditional branch (`b.vs`/`jo`). There is no Ryo-side fix: the only local alternatives (range-guard `icmp`s, or switching to `trapz`/`trapnz`) cost more than they save or bypass the `ryo_panic` message/exit-code contract (previously considered and rejected when the panic guards were introduced). On upgrade, verify by disassembly diff of the fibonacci and collatz hot paths.

---

### I-167 — Systematic audit of the runtime FFI boundary beyond the known gaps

**Severity:** Cleanup
**Area:** runtime

**Files:** `runtime/src/lib.rs` (all `#[unsafe(no_mangle)]` entry points)
**Summary:** Two robustness gaps at the C-ABI boundary were fixed directly (conflated abort modes for OOM vs capacity overflow, and debug-only null checks on `ryo_print` / `ryo_panic` / the slice path), but they were found by inspection, not by a systematic pass. Other entry points may have similar under-checked inputs: untrusted `len`/`cap` values that flow into `write_all`/`memcpy`/allocation size arithmetic, raw pointers beyond the three known sites, target-dependent ABI assumptions, and panic/abort paths whose exit codes or messages are load-bearing for codegen assumptions. Record pointer nullability, element cardinality, and lifetime expectations at each boundary; raw C pointers do not establish those contracts.
**Gate:** The runtime boundary audit can proceed under the current FFI and `unsafe` design. Changes that promise isolation from faulty or hostile native dependencies—such as copy-only crossings, opaque checked handles, separate stacks/heaps, or sandboxing—need a separate design review and explicit human approval.

**References:** [Zig language reference, C interoperability](https://ziglang.org/documentation/master/#C) documents C-ABI types, ambiguous C-pointer shapes, and the need to match target triples and C flags during header translation to avoid ABI mismatches; [Vale, “Fearless FFI”](https://verdagon.dev/blog/fearless-ffi) distinguishes memory-safe crossings from containment of unsafe dependencies; Ryo's current policy is in [Specification §4.11 and §17](docs/specification.md).

**Resolution:** One audit pass over every `#[unsafe(no_mangle)]` function in `runtime/src/lib.rs`: for each, enumerate the caller contract (which args are trusted vs attacker/bad-codegen-controlled), the ABI target assumptions, and each pointer's nullability, cardinality, and lifetime; confirm each unsafe dereference is guarded or documented, and confirm each abort path reports a distinct, accurate message. Fix what's found in the same pass; it's a small file.

---

### I-172 — Consuming struct update has no ergonomic form: move + mutate + return dance, no update sugar, no clone

**Severity:** Cleanup
**Area:** ownership

**Files:** `ryo-frontend/src/ownership/aggregates.rs` (`check_field_move_out` :184, E0043), `docs/specification.md` (§5.1 ownership rules; §4.5 struct literals; the operator-uniqueness rule reserving `..` for type bounds), `benchmarks/struct_records/` (the motivating measurement)
**Summary:** Updating one field of an owned struct into a new value — the everyday "record update" — currently takes three statements: `mut q = p; q.age = q.age + 1; return q` (with a `move` parameter, since parameters borrow by default). Moving a single field out is rejected (E0043: fields move only with the whole struct), and there is no clone builtin, so the shorter `Person{name=p.name, age=p.age+1}` shape is inexpressible. The struct_records benchmark quantified the trap: the natural transliteration that re-derives the field costs ~1.8x walltime versus the move+mutate form (36.9 ms → 20.1 ms, commit `cb462b1`), so users who don't know the idiom write measurably slow code. Two candidate fixes exist but both are deferred design decisions: (a) struct-update syntax sugar — note Rust's `..p` spelling collides with the spec's operator-uniqueness rule (`..` is reserved for type bounds), so a different spelling would be needed; (b) same-type duplication via the `Clone` trait already designed for the v0.2/v0.3 trait milestone (see `docs/dev/record_view_materialization.md` §2), which would also cover the harder duplicate-and-modify case where the original must survive.
**Resolution:** Revisit at the trait milestone, with the design space already mapped by the Python comparison (2026-09-11). Python's `Person(p.name, p.age + 1)` one-liner works because reference semantics + refcounting make the field read a retain, and `str` immutability makes the aliasing safe; Ryo's uniquely-owned `str` can express the same surface syntax only as a move (unsound from a borrow — double free) or a hidden clone (O(n) + alloc). That splits the problem cleanly on the *liveness of the source*, not the syntax: (1) **Consuming case** — `move` parameter (or any binding) that is dead after the struct literal: moving the field out is sound, the struct is being consumed field-by-field. Relaxing E0043 for dead-parent field reads (the last-use analysis eager destruction already runs) gives Python's ergonomics at zero runtime cost and matches the M8.1 roadmap's prediction that field-by-field move tracking would follow from the same dataflow. (2) **Duplicate-and-modify case** — borrowed parameter or live source: a borrow guarantees the parent stays alive, so no liveness relaxation can ever apply; the field read must be a retain or a clone. Auto-clone here is rejected as a hidden-cost footgun — the struct_records trap measured exactly this work at ~1.8x walltime, and making it the default meaning of innocent syntax would recreate the trap everywhere; auto-share is impossible without changing the field's declared representation to `shared[T]`. The explicit options are the right ones: `.clone()` via the planned `Clone` trait (v0.2/v0.3, see `docs/dev/record_view_materialization.md` §2, visible cost) or a `shared[T]` field (retain, visible in the type, spec §5.6). The target end-state is therefore: same syntax, semantics selected by ownership context — borrowed source requires `.clone()`, moved-from dying source compiles as a field move — with any update sugar (spelling must avoid the `..` collision) as optional ergonomics on top of (1). Until then the move + mutate + return pattern is the documented idiom — make sure the struct documentation states it explicitly so users don't rediscover the slow path. The keep-original case has a dedicated tracking benchmark, `benchmarks/struct_records_reuse/` (added 2026-09-11): Ryo clones by hand (`p.name + ""`) and lands with Rust, while Swift/Go/Python share cheaply — the gap the `Clone` trait, `shared[T]`, or a small-string optimization would close.

---

### I-184 — Promote-on-view spill slot is re-written and re-checked every loop iteration for a loop-invariant base

**Severity:** Cleanup
**Area:** codegen

**Files:** `ryo-backend/src/codegen/views.rs` (`emit_ensure_heap_for_view_base` promo-slot path)
**Summary:** When a view's base owner was promoted (heap-buffered for aliasing), every slice/view derivation re-emits the spill sequence: store the owner (ptr, len, cap) triple plus a spilled flag into a stack slot, then load and branch on the flag — even when the base is loop-invariant and the slot contents never change. In `benchmarks/string_slicing`'s `count_fox` this is ~12 extra aarch64 instructions per scan iteration (measured by disassembly, 2026-09-17), a large share of the remaining gap to Rust after the slice/eq inlining work.
**Resolution:** Hoist the promo-slot spill and flag initialization out of loops (loop-invariant-code-motion on the spill sequence), or skip the slot write entirely on the heap/static fast path and keep the owner triple in registers when its liveness allows.

---

### I-185 — `x % 2^k == 0` comparisons lower through the full signed-remainder sequence

**Severity:** Cleanup
**Area:** codegen

**Files:** `ryo-backend/src/codegen/expr/mod.rs` (`TirTag::IMod` lowering :356), `ryo-backend/src/codegen/arith.rs` (`CompoundOp::Mod`)
**Summary:** Cranelift's egraph rewrites `srem x, 2^k` into the sign-corrected remainder sequence (on aarch64: `lsr`/`add`/`and`/`sub` + `cbz`, 5 instructions) and has no rule folding `srem x, 2^k == 0` into a bit test — but the comparison is sign-invariant: `x % 2^k == 0` iff `(x & (2^k - 1)) == 0` for negative `x` too. In `benchmarks/collatz` the `n % 2 == 0` parity check is ~4 of the ~9 extra per-iteration instructions vs Swift (LLVM emits a single `tst x, #1`; measured by disassembly, 2026-09-22 — see that README's gap breakdown).
**Resolution:** Pattern-match at CLIF emission: when an `IMod` by a power-of-two constant feeds an equality comparison against 0, emit `band x, 2^k - 1` + `icmp eq 0` instead of `srem`. Upstreaming an egraph rule matching `icmp eq (srem x, pow2), 0` would benefit all Cranelift users, but the local peephole does not depend on it.

---

### I-186 — No function inlining; small hot callees pay full call overhead

**Severity:** Cleanup
**Area:** sema

**Files:** `ryo-frontend/src/` (TIR-level inlining pass, post-sema alongside ownership), `ryo-backend/src/codegen/mod.rs` (call sites)
**Summary:** Cranelift has no inliner by design, so every Ryo function call is a real call. In `benchmarks/collatz`, `collatz_steps` is called once per seed (1M calls), each paying an `stp x29, x30` frame setup/teardown that Rust and LLVM eliminate by inlining the callee into the caller's loop (disassembly, 2026-09-22). Minor for collatz (~ms), but it also blocks cross-function constant propagation and guard elision in general.
**Resolution:** Add a TIR-level inlining pass for small functions (size threshold, e.g. single-block bodies), cloning the per-function TIR arena into the caller before codegen — the per-function arena design makes this a `Tir::clone` plus `TirRef` remapping. Verify by disassembly that `collatz_steps` disappears into `main` and the collatz ratio improves.

---

### I-188 — Call-heavy workloads pay full call+guard overhead per token; no inlining anywhere in the backend

**Severity:** Cleanup
**Area:** codegen

**Files:** `ryo-backend/src/codegen/expr/mod.rs` (`emit_call` :900 — function-call emission), `benchmarks/json_validate/` (evidence)
**Summary:** `benchmarks/json_validate` (recursive-descent JSON validator; 2.95 MB document, 12 validation passes; measured 2026-09-23, M3 Pro): Rust 5.0 ms, Go 41.0 ms, Swift 58.2 ms, Ryo AOT 98.4 ms (19.7x vs Rust), Ryo JIT 118.2 ms, Python 2350 ms — same byte-identical algorithm in all languages. The validator is a deep per-token call tree (`parse_value` → `parse_object`/`parse_array` → `parse_value` …) and Cranelift has no inliner, so every byte pays a real call+return, and each position update additionally pays the spec §18 checked-arithmetic guard (which lowers unfused per I-165). Flat-loop benchmarks amortize both costs (`string_slicing` sits at ~1.7x vs Rust); call-heavy workloads compound them. The measured ordering (Rust < Swift < Go < Ryo) tracks inlining capability exactly.
**Resolution:** Two independent levers: (1) the flag-fusion fix of I-165 removes the per-guard waste; (2) reduce call overhead — a small inlining pass for hot leaf helpers (the `skip_ws`/`match_lit`/digit-check class), either on TIR before codegen or as a Cranelift-level pass, or a cheaper internal calling convention when the callee's shape is known (no destination-slot discipline). Re-run `benchmarks/json_validate` after each lever and record the multiple in its README.

---

### I-189 — W0004 shared-loop clause matches post-loop reads by name

**Severity:** Cleanup
**Area:** ownership

**Files:** `ryo-frontend/src/ownership/materialization.rs` (`chain_outlives_loop_iteration` :355)
**Summary:** Conservative miss in the `RedundantToBytes` lint's shared-loop clause, resolving toward no-warning (the lint's stated philosophy), so users merely miss a valid `as_bytes()` hint: `chain_outlives_loop_iteration` matches post-loop reads of the binding by NAME, so a same-named shadowed binding read after the loop also suppresses (in-loop copy `b = s.to_bytes()` read only inside the loop, then a fresh `b` declared and read after it). The name match is load-bearing — dropping it breaks the legitimate `mut`-binding-reassigned-in-loop suppression because the loop merge seats the post-loop read on a different owner than the in-loop copy chain (same reseating imprecision as the loop-merge owner work). (The entry's other half — a straight-line receiver hazard ranked after the copy's last use — is fixed: hazards now suppress only up to the chain's last read.)
**Resolution:** Resolve post-loop `Var` reads through scope-aware binding identity instead of name matching; this needs the loop merge to preserve per-binding owner provenance, not a local lint tweak. Extend the shared-loop regression tests when it lands.

---

### I-192 — Evaluate linking the `ryo` compiler binary itself against musl

**Severity:** Correctness / Hygiene
**Area:** ci-benchmarks

**Files:** `.github/workflows/ci.yml` (new build/test lane), `build-support/src/lib.rs` (archive per `TARGET`, already correct), cargo config for the musl linker, `docs/dev/implementation_roadmap.md`
**Summary:** AOT binaries are statically musl-linked since `f7afe7e`, but the compiler binary itself stays host-glibc on Linux — so `ryo run` (JIT) still allocates through the host glibc while `ryo build` binaries use musl malloc. The two flavors can diverge on memory bugs (observed 2026-09-28: the loop-exit double-free family crashed under glibc JIT on both macOS and Linux while a musl AOT binary ran clean — likely heap-layout luck, but it made JIT-vs-AOT behavior inconsistent). Linking `ryo` for `aarch64/x86_64-unknown-linux-musl` is cheap: both targets are Rust tier-2 with std, and the pinned Zig toolchain can serve as the musl linker (`-C linker="zig cc" -C link-args=-target <arch>-linux-musl`), with the runtime staticlib already rebuilding per `TARGET` through `build-support`. Benefits: one allocator story across JIT and AOT, and a static compiler binary that runs on any Linux regardless of host glibc (the playground/container story). Caveats: (1) Valgrind's musl support is partial and ASan effectively doesn't support musl — the `asan_smoke`/`valgrind_smoke` lanes need the glibc build, so musl is an additional flavor, not a replacement; (2) musl mallocng is slower under allocation-heavy multithreaded load (the caveat recorded in the resolved static-musl evaluation) — if it shows up in profiles the answer is a custom allocator in `ryo-runtime`; (3) needs a CI musl build+test lane and a distribution decision.
**Resolution:** Add a CI job building the workspace for `aarch64-unknown-linux-musl` (zig cc as linker) with a smoke `cargo test` subset that avoids sanitizer lanes; measure the compiler's own build+bench suite against the glibc build; if acceptable, make the musl compiler the published Linux artifact while CI keeps glibc for sanitizer coverage. Record the decision in the roadmap next to the musl AOT note.

---

### I-193 — Attributes only parse on struct and enum definitions; functions and other items cannot carry them

**Severity:** Blocking
**Area:** frontend-parser

**Files:** `ryo-frontend/src/grammar/statements.rs` (attribute placement rule; `attr_group_parser` :642), `ryo-frontend/src/grammar/enums.rs` (`attributed_type_decl_parser` :368 — the placement gate), `ryo-frontend/src/lexer.rs`, `ryo-core/src/diag.rs` (`ParseDiag::UnknownAttribute`/`MisplacedAttribute` note text), `docs/specification.md` (§2, §19)

**Summary:** Milestone 9.1 introduced `#[...]` attributes restricted to struct definitions; an attribute before a function or any other item is a compile error (the misplaced-attribute diagnostic, "attributes are only supported on struct definitions"). Roadmap features that need function attributes — the testing framework's `#[test]`, contracts (`#[pre]`/`#[post]`), `#[no_mangle]` (spec §19) — are blocked until placement widens. The groundwork is already M30-ready: the lexer exposes `#[` everywhere and the parser's attribute *contents* are generic (`ident` + optional parenthesized comma-list), so the change is the placement rule, per-name recognition with per-item validation, and the misplaced-attribute message (`ParseDiag::MisplacedAttribute`).

**Resolution:** Lands with Milestone 30 (the general attribute system) at the earliest; a narrower interim step (e.g. `#[test]` only) would widen the placement rule for functions without the full system.
**Update (2026-10-09, Milestone 11):** Placement widened to enum definitions and the diagnostic text now reads "attributes are only supported on struct and enum definitions". Functions and other items are still rejected; the rest of this entry stays open.

---

### I-195 — E0032 rejects disjoint field borrows: Rule-7 overlap check resolves `&p.x` to the root owner, no path sensitivity

**Severity:** Correctness / Hygiene
**Area:** ownership

**Files:** `ryo-frontend/src/ownership/walk.rs` (`analyze_call`/`inout_uses` Rule-7 partition :1029-1154, look-through :1132-1138), `ryo-frontend/src/ownership/views.rs` (`projection_root` :39), `ryo-frontend/src/ownership/aggregates.rs` (`struct_root` :38), `bug_reports/bug_e0032_disjoint_field_borrows.ryo` (repro)

**Summary:** `f(&p.a, &p.b)` — two `inout` borrows of distinct fields of one struct — is rejected with E0032 "cannot borrow `p` as mutable more than once in the same call"; the diagnostic names the root binding, and the genuinely-aliasing `f(&p.a, &p.a)` produces the identical message. Alpha-tester report, verified on current main. Root cause: the partition's `projection_root` look-through resolves any `FieldAccess` chain to its ROOT owner ("`&p.x` is the one mutable borrow of `p` for the call's duration", the M9 comment), and the Rule-7 partition compares root owners — no field-path disjointness anywhere. Immutable field reads alias the root too, so `f(&p.a, p.b)` is also rejected (conservative, safe direction). Tester matrix, all confirmed: `(&p.a, &p.a)` → E0032 (correct), `(&p.a, &p.b)` → E0032 (false positive), `(&b, &b.value)` → E0032 (correct); single-field `f(&p.x)` and two distinct variables are accepted. Spec status: the language reference documents a field as a valid inout target, the precise borrow-checker algorithm is an acknowledged gap, and spec §5.8 explicitly lists disjoint field borrows among "the rules restrict" cases with a mechanical rewrite (split calls / hoisted reads) — so the checker matches the spec today. Severity: filed Correctness/Hygiene rather than Blocking because no roadmap feature depends on disjoint field borrows (concurrency disjointness is `std.slice.split_mut` by design). Hylo's mutable-value-semantics work provides a useful precedent: compare access paths at call boundaries, and keep unknown index overlap conservative. This does not imply adopting Hylo's value-copying or projection semantics wholesale.

**Gate:** The issue is research/planning only until explicit human approval authorizes this language-visible Rule 7 change. Keep current rejection behavior until then.

**References:** [Hylo introduction](https://hylo-lang.org/introduction/) (temporary projections without first-class references); Racordon et al., [“Implementation Strategies for Mutable Value Semantics”](https://www.jot.fm/issues/issue_2022_02/article2.pdf), §2 and §3 (independent value paths and static inout path uniqueness).

**Resolution:** Compare full field-access paths (or a path-prefix disjointness test) in the Rule-7 partition instead of root owners; keep the root-owner fallback for non-struct bases. When it lands, differentiate the E0032 message so the aliasing case (`&p.a, &p.a`) can name the field. Until then the workaround is splitting the call per field.

**Priority recommendation:** High-priority ownership correction after M13, M13.8, and M16. Schedule around M18 and before M25; M18 can retain conservative indexed-element rejection. This is not alpha-blocking because current behavior is conservative and has documented workarounds, but it should not slip to v0.2. Methods will not fix free functions that borrow multiple fields, and collections increase the value of place-based tracking.

---

### I-196 — Lint: warn when an `inout` parameter is never mutated in the callee (pass by borrow instead)

**Severity:** Correctness / Hygiene
**Area:** ownership

**Files:** `ryo-core/src/diag.rs` (new W-code, next in the W0001–W0004 family), `ryo-frontend/src/ownership/walk.rs` (inout params are already keyed `Owner::Param(name)` — the walk can classify writes vs reads per param), `landing/reference/index.html` (diagnostics table, when shipped)

**Summary:** `fn sum(inout x: int, inout y: int)` that only reads x and y compiles with no warning, so the `inout` is a false mutation contract: the call site needs `&`, Rule-7 consumes the arguments as mutable borrows (making otherwise-fine calls collide — `sum(&p.a, &p.b)` trips E0032 from I-195 even though nothing is written), and signature readers believe mutation happens when it does not. Alpha-tester observation on the disjoint-fields repro's own `sum`. Precedent: the W-family `RedundantMove` warning ("`move` on a Copy-typed parameter — accepted, but redundant") — same shape: accepted, but the annotation lies. Repro: `bug_reports/bug_inout_never_mutated.ryo`.

**Resolution:** After walking a callee body, emit a W-code at the signature for each `inout` param with no recorded write: "parameter `x` is never mutated — declare it as a plain (borrowed) parameter", with a fix-it dropping `inout` and the call-site `&`. Writes that must suppress it: assignment/compound assignment to the param or its fields, `str_push`/`bytes_push`-style inout builtins on it, re-passing as `&param` to another inout param, writes through a view rooted in it. Conservative toward silence per the W-lint philosophy. Nested/hidden writes behind calls the param is *immutably* passed to do not count (a read is a read).

---

### I-201 — Process-wide argv state has no isolation contract; concurrent hosted executions can mix generations

**Severity:** Correctness / Hygiene
**Area:** runtime

**Files:** `runtime/src/lib.rs` (ARGC/ARGV globals, `ryo_rt_init`, `ryo_process_argc`, `ryo_process_argv`), `ryo-backend/src/codegen/mod.rs` (entry shim emitting the init call), `ryo-backend/src/codegen/jit.rs` (trampoline and runtime symbol table)

**Summary:** The M9.2 argv state is process-wide: two atomics (`ARGC: AtomicIsize`, `ARGV: AtomicPtr<c_char>`) written by `ryo_rt_init` at hosted-`main` entry and read by the `process_argc`/`process_argv` intrinsics. The single-writer contract ("init exactly once, before any read") is enforced only by documentation. A second `ryo_rt_init` overlapping an active reader can interleave — `ARGC` from the newer call, `ARGV` from the older — and because the table is borrowed rather than copied, a count/table generation mix indexes past the older table's bounds and hands the out-of-bounds slot to `strlen`, which then scans arbitrary host memory. The Release/Acquire publication pair (data-then-flag) is verified by a threaded Miri test but only covers a single publication; it says nothing about re-init or cross-execution lifetime. Today's execution shapes never overlap hosted runs in one process (the `ryo run` CLI runs one program per process; AOT is one per process), so the exposure is conditional — but it gates the planned core/embedding flavour, where a host running multiple scripted executions per process is the entire point. Raised by the M9.2 PR's security-architecture review; no supported entry point can trigger it today. Same host-policy bucket, for the same future flavour: `process_env` reads the host environment with no allowlist (intentional capability in the CLI model), and the interim `io_read_line` accumulates stdin with no line-length cap — both need an explicit host-data/resource policy for untrusted embedding.

**Resolution:** Use the execution-owned argument storage and lifecycle proposed in I-290. Keep argument count and table in one context with a single lifetime. Hosted entry installs that context, and nested exit restores the previous context. Prevent overlapping executions from observing another context or retaining its released storage. Whole-execution serialization can guard an interim implementation, but must not replace the context boundary. Define environment access and input limits separately under explicit host-policy review. Preserve current CLI behavior until that review authorizes changes.

**Validation:** Test repeated initialization, nested hosted calls, failed entry, and argument lifetime through exit. When concurrent hosted execution is enabled, test isolation with different argument counts and contents. Retain the single-publication memory-order tests, but do not treat them as evidence for context reinitialization or isolation.

---

### I-208 — Lowercase type names half-work: enum defines and unit-accesses fine, payload construction redirects

**Severity:** Correctness / Hygiene
**Area:** frontend-parser

**Files:** ryo-frontend/src/grammar/enums.rs (uppercase receiver gate), ryo-frontend/src/sema/expr/methods.rs (lowercase_enum_method_receiver :25)

**Summary:** User-defined types are PascalCase by documented convention (docs/AGENTS.md), but the convention is enforced selectively: a lowercase enum (enum color: red(v: int)) defines without complaint, and unit access color.red works; only payload construction (color.red(5)) redirects — after the M11 fix with an enum-aware diagnostic and PascalCase hint, but still a use-site surprise for a definition the compiler accepted. Structs have no equivalent enforcement anywhere, so the two type kinds also differ from each other. DX review against the 'as simple as Go' bar: Go never half-accepts — its naming convention is enforced by style tooling and review culture (staticcheck, revive), not the compiler, and lowercase types are fully first-class; the language never accepts a definition and then surprises you at a use site.

**Resolution:** Pick one: (a) enforce PascalCase user-defined type names uniformly at declaration (structs and enums) with a clear convention error — cheap, makes the documented convention a rule, removes the half-working state; or (b) make naming irrelevant by moving disambiguation fully to sema — parse every X.Y(...) as a method call and reinterpret as EnumLit when X resolves to an enum type (the X.Y{...} brace form is already unambiguous at parse), which makes lowercase types fully first-class at the cost of parser+sema churn in the postfix machinery. Recommended: (a) now if the convention is the policy; (b) when the parser architecture next needs touching anyway.

---

### I-217 — Implement bounded Flow IR inlining before ABI lowering

**Severity:** Cleanup
**Area:** core-ir

**Files:** ryo-core/src/flow.rs, ryo-core/src/flow/, ryo-core/src/tir.rs, ryo-frontend/src/ownership/, ryo-driver/src/pipeline/, ryo-backend/src/codegen/, docs/dev/architectural_fixes/pipeline_migration.md, benchmarks/json_validate/, benchmarks/collatz/

**Summary:** I-186 and I-188 record call overhead, but their proposed TIR/backend placement predates the Flow pipeline. Record the implementation sequence from docs/dev/architectural_fixes/pipeline_migration.md. Small JSON validator helpers are candidates for bounded inlining. The expected speedup is unmeasured. Cranelift 0.136.1 also provides `Context::inline` and the `Inline` trait. Evaluate these as optional backend machinery, not as a replacement for language-level Flow inlining. Ryo must supply verified, legalized callee bodies with matching signatures and bounded selection rules. A backend experiment must preserve cleanup, source provenance, and stack-guard behavior. Reference: [Cranelift inlining infrastructure](https://docs.rs/cranelift-codegen/latest/cranelift_codegen/inline/index.html).

**Resolution:** (1) Complete the required Flow storage, cleanup, phase-validation, and analysis-invalidation contracts, including explicit storage lineage, cleanup firing points, and promotion lifetimes. (2) Define body cloning and mutation contracts. Remap TIR instructions, side arenas, Flow blocks, places, joins, cleanup references, and source provenance. Keep cached source bodies unchanged. (3) Add bounded inlining over concrete language-level Flow bodies before ABI lowering. Start with small direct callees returning scalar values, including borrowed bytesview parameters. Exclude unsupported ownership and effect cases. This first version does not require generics, comptime, ARC, or concurrency. (4) Split the caller block at the call. Evaluate arguments exactly once in original order. Bind parameters, clone the callee, and route returns to a continuation and result. Preserve borrow/move semantics, cleanup order, and exceptional exits. (5) Preserve or recompute affected analyses. Validate transformed bodies and cleanup obligations. Keep the unoptimized path valid. (6) Bound callee size, expansion depth, and caller growth. Detect recursive cycles and prevent unbounded expansion. (7) Test multiple returns, side effects, short-circuit evaluation, borrowed views, shadowing, and recursion limits. Add owned-value, replacement, destruction, and sanitizer coverage as those shapes become eligible. Compare execution with the pass enabled and disabled. (8) Measure JSON validation, collatz, and compiler benchmarks against the same base. Start with is_hex_digit, skip_ws, and match_lit candidates. Inspect generated code for removed calls. Record execution time, compile time, code size, toolchain versions, and remaining hot paths. Do not promise Rust parity or attribute the entire gap to call overhead. Reference: https://fitzgen.com/2025/11/19/inliner.html

---

### I-225 — Short literal equality emits one load and comparison per byte

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/src/codegen/str_ops.rs

**Summary:** The inline literal equality path emits one I8 load and comparison per byte for literals up to 16 bytes. An eight-byte parameter comparison retains eight ldrb instructions and eight cmp/cset sequences in AArch64 AOT machine code with opt_level=speed. Cranelift 0.136.1 provides emit_small_memory_compare, which uses integer-width loads for supported equality sizes. This is a demonstrated code-shape opportunity; runtime improvement is not measured.

**Resolution:** Benchmark wider bounded loads against the current byte path for str and bytes equality and inequality. Evaluate emit_small_memory_compare or immediate packed-literal comparisons for 2, 4, 8, and 16 bytes; retain an appropriate path for other lengths because the helper can fall back to memcmp. Preserve the length guard, unaligned view support, empty/null handling, and exact allocation bounds. Never widen the existing trusted aligned flags without an alignment proof. Verify AArch64 and x86-64 machine code, runtime performance, compiler cost, and code size before selecting the lowering.

---

### I-226 — Evaluate explicit CPU feature profiles for AOT compilation

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/src/codegen/mod.rs, ryo-backend/src/codegen/jit.rs, ryo-driver/src/pipeline/, ryo/src/main.rs, docs/dev/proposal_incremental_compilation.md

**Summary:** AOT construction uses isa::lookup(target_triple) without explicit CPU features. The JIT builder already detects host features. AOT therefore cannot select an explicit native CPU profile for programs that can benefit from optional instructions. This is an optimization opportunity, not a measured regression.

**Resolution:** Define a portable default and an explicit native CPU option. Evaluate named CPU profiles and explicit feature sets without changing language semantics. Use host detection only for a compatible host target; reject incompatible target/profile combinations. Keep target features separate from the Rust runtime build configuration. Include effective CPU features in artifact keys and diagnostic output. Compare baseline and native machine code for feature-sensitive kernels on AArch64 and x86-64. Measure execution time, code size, and compiler cost; feature selection alone does not perform loop vectorization. Reference: https://docs.rs/cranelift-native/latest/cranelift_native/fn.builder.html .

---

### I-227 — Evaluate direct AOT calls to statically linked runtime symbols

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/src/codegen/expr/mod.rs, ryo-backend/src/codegen/mod.rs, ryo-backend/src/codegen/jit.rs, ryo-backend/src/linker.rs, ryo-backend/src/codegen/tests.rs

**Summary:** declare_runtime_fn declares runtime symbols with Linkage::Import. On AArch64 AOT, inspection of a program that prints a bool and an int showed runtime address loads followed by indirect blr instructions. Calls to Ryo functions used direct bl instructions. The executable links the runtime archive, but codegen does not communicate a proven symbol-placement contract to Cranelift. Runtime gains are unmeasured.

**Resolution:** Evaluate an AOT-specific symbol policy using ExtFuncData.colocated only when final linkage guarantees non-preemptible symbols and supported relocation distances. Keep the JIT policy independent because runtime addresses can be outside direct-call range. Do not replace imports with local definitions without providing their bodies. Reproduce with a function returning its int parameter plus one and main printing its result; inspect the runtime conversion, print, and panic calls. Test Mach-O, ELF, and COFF relocation behavior, large executables, and all supported linking modes. Preserve diagnostics and exit behavior. Compare code size, execution time, and compiler cost. Reference: https://docs.rs/cranelift-codegen/latest/cranelift_codegen/ir/struct.ExtFuncData.html#structfield.colocated .

---

### I-228 — Evaluate proven memory facts for Cranelift load optimization

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/src/codegen/expr/mod.rs, ryo-backend/src/codegen/str_ops.rs, ryo-backend/src/codegen/structs.rs, ryo-backend/src/codegen/bytes.rs, ryo-core/src/flow.rs, ryo-frontend/src/ownership/

**Summary:** Backend memory operations mostly supply trusted flags, which establish alignment and non-trapping access at the current instruction. Codegen does not supply readonly, alias-region, or can_move facts. Cranelift alias analysis is already enabled; the missing opportunity is proven input facts. No runtime gain is established.

**Resolution:** Define memory facts from allocation provenance, ownership, effects, and lifetime before attaching flags. Start with stable immutable literal storage and clearly disjoint storage categories. readonly requires no mutation during the entire function invocation; a borrowed parameter or immutable binding does not establish this. can_move requires safety across control-flow changes; bounds-check-dependent loads and storage freed later do not qualify without stronger proof. Keep overlapping views in compatible alias regions and treat unknown aliases conservatively. Calls remain alias-analysis barriers unless the pinned Cranelift API supports stronger semantics. Test mutation through aliases, replacement, promotion, empty/null values, views, and loads dominated by guards. Compare generated loads and runtime results with annotations disabled. Reference: https://docs.rs/cranelift-codegen/latest/src/cranelift_codegen/ir/memflags.rs.html .

---

### I-229 — Benchmark Cranelift speed_and_size against the current speed profile

**Severity:** Cleanup
**Area:** ci-benchmarks

**Files:** ryo-backend/src/codegen/mod.rs, ryo-backend/src/codegen/jit.rs, ryo-backend/benches/backend.rs, benchmarks/

**Summary:** JIT and AOT hardcode opt_level=speed. Cranelift also provides speed_and_size, but Ryo has no recorded comparison that establishes whether it improves executable size or instruction-cache behavior for representative workloads. This is an evaluation task, not a claim that the current default is wrong.

**Resolution:** Run controlled A/B comparisons of speed and speed_and_size with identical source, compiler, runtime, target features, and linker settings. Compare string slicing, JSON validation, call-heavy code, recursion, and large functions. Record generated-function size separately from runtime archive and final executable size. Measure execution time, backend compilation time, and peak compiler memory for JIT and AOT. Verify program output and failure behavior. Retain speed unless evidence supports a different default or an explicit profile. Check CodSpeed compile-time results before accepting a tradeoff. The pinned settings contract defines speed_and_size as speed plus size-oriented transformations; see Cranelift shared settings documentation: https://docs.rs/cranelift-codegen/latest/cranelift_codegen/settings/index.html .

---

### I-230 — Evaluate Cranelift function caching for repeated backend compilation

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/Cargo.toml, ryo-backend/src/codegen/mod.rs, ryo-backend/src/codegen/jit.rs, ryo-driver/src/pipeline/, docs/dev/proposal_incremental_compilation.md

**Summary:** Ryo does not enable the Cranelift incremental-cache Cargo feature or use its compiled-function cache primitives. Cranelift 0.136.1 provides Context::compile_with_cache and lower-level serialization helpers. These can reduce repeated code generation, but do not improve emitted machine code or replace frontend dependency tracking.

**Resolution:** Prototype cache-disabled, cold-cache, warm-cache, and edited-function builds. Follow the phase and dependency contracts in docs/dev/proposal_incremental_compilation.md. Account for compiler and Cranelift versions, target ISA and CPU features, optimization flags, runtime ABI/profile, and all body, layout, and inline dependencies. Verify symbol remapping, relocation reconstruction, and current-module installation for JIT and AOT. Preserve required unwind and source metadata; raw define_function_bytes integration alone may omit metadata handled by normal module compilation. Do not persist JIT process addresses. Treat unusable entries as cache misses and bound storage growth. Measure lookup cost, warm-build improvement, memory, and storage separately. Use the experimental cache checks during validation. Reference: Cranelift 0.136.1 src/incremental_cache.rs and https://docs.rs/cranelift-codegen/latest/cranelift_codegen/struct.Context.html .

---

### I-236 — Evaluate explicit mutation effects for function APIs

**Severity:** Cleanup
**Area:** ownership

**Files:** docs/specification.md; ryo-frontend/src/ownership

**Summary:** After place-path borrowing is addressed, evaluate whether APIs need explicit contracts that state which argument paths a function may mutate. Also evaluate a Hylo-style temporary projection for APIs that select one of several inputs and mutate the selected place without returning a first-class reference. Inferred effects can make downstream code stop compiling when an implementation changes, so compare ergonomics and API stability against concrete Ryo use cases before proposing syntax.

**Gate:** Evaluation only until concrete Ryo use cases justify a proposal. Any new projection syntax, mutation-effect contract, or change to borrow behavior requires explicit human approval before implementation.

**References:** [Hylo introduction](https://hylo-lang.org/introduction/) (`longer_of` temporary projection); Racordon et al., [“Implementation Strategies for Mutable Value Semantics”](https://www.jot.fm/issues/issue_2022_02/article2.pdf), §3–5 (subscripts/projections, inout path uniqueness, and implementation strategy).

**Resolution:** Collect use cases that remain awkward with call-scoped, field-granular borrows. If they justify the feature, write a design proposal with explicit signature contracts, compatibility rules, and diagnostics. Otherwise document why current inout modes are sufficient.

---

### I-237 — Define FFI representation and conversion contracts before implementation

**Severity:** Correctness / Hygiene
**Area:** docs-spec

**Files:** docs/specification.md; docs/dev/implementation_roadmap.md; ryo-backend/src/codegen

**Summary:** Before implementing Ryo FFI, define a per-type boundary contract covering layout, size, alignment, valid values (including trap and niche representations), ownership, and pointer lifetime. Decide which values can cross directly and which need checked temporary storage with writeback for mutable arguments. Bindgen output must not imply safety from ABI translation alone: imports still assert symbol, calling convention, signature, ownership, lifetime, mutability, and aliasing contracts.

**Gate:** Research and design only until explicit human approval. Do not add FFI syntax, accept new types across the boundary, or change ownership/conversion semantics before that approval.

**References:** [CO3 documentation](https://docs.rs/co3/latest/co3/) (soundness-first FFI, borrowed/cloned defaults with explicit ownership transfer, checked temporary conversions for non-robust representations, and import/export safety contracts); Ryo's [FFI roadmap section](docs/dev/implementation_roadmap.md) (CO3 design reference and candidate decisions).

**Resolution:** Write an FFI design matrix for every supported parameter and return type, including C pointer nullability/cardinality, slice pointer-plus-length lowering, move opt-in, borrowed/cloned defaults, fallible conversion and writeback behavior, opaque handles, callbacks, and failure handling. Align generated call signatures with the target ABI and add boundary tests before enabling each type. Obtain explicit approval for the language-visible contract before implementation.

---

### I-241 — ASan does not instrument Cranelift-generated code

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** ryo-backend/src/codegen/, ryo/tests/asan_smoke.rs, scripts/run_linux_tests.sh

**Summary:** The ASan smoke suite instruments the Rust compiler and runtime, but Ryo functions emitted by Cranelift do not pass through LLVM ASan instrumentation. ASan can catch some allocator errors at runtime boundaries, but it cannot reliably check heap accesses made directly by generated code. The current Valgrind lane covers those instructions.

**Resolution:** Evaluate a Cranelift-compatible way to add address checks to generated code. Add a smoke test that proves ASan detects an invalid memory access made by generated Ryo code. If direct instrumentation is not feasible, document the exact ASan coverage and keep Valgrind as the memory-access check for generated code.

---

### I-243 — Unify test layout across ryo-frontend: one tests/ convention, one file-naming scheme

**Severity:** Cleanup
**Area:** tooling

**Files:** ryo-frontend/src/ownership/tests/ (dir form), ryo-frontend/src/{sema,grammar,astgen} tests.rs + siblings, ryo-frontend/src/sema/tests/ (child dir of the tests.rs file module)

**Summary:** Three different test organizations coexist for the same job. (1) ownership uses a directory module: tests/mod.rs + 19 feature files. (2) sema/grammar/astgen use a file module tests.rs with feature splits as siblings — but with two naming schemes: sema names them tests_<feature>.rs (tests_borrows, tests_str_views, tests_match_*), grammar/astgen name them <feature>_tests.rs (struct_tests, enum_tests, match_tests). (3) sema additionally nests a child-module directory tests/ under its tests.rs file module (warning_buffer.rs). Root cause of the split: 'mod tests;' resolves to tests.rs OR tests/mod.rs, never both, so each module is locked into whichever form it first chose, and the 2026-10-19 size-cap splits followed whatever local precedent each module had. Costs: every contributor learns a per-module convention; future cap-driven splits land unpredictably; helper-visibility patterns (pub(super) widening) differ per form; grepping for a test requires knowing the local scheme. Cosmetic only — zero behavioral impact.

**Resolution:** Pick one convention and migrate purely (file moves + module-declaration updates, no test edits). Recommended: directory form everywhere (ownership/tests/ proves it scales), which also frees the sibling namespace and unifies helper sharing on one pattern; alternatively keep file form everywhere. Naming: pick one of tests_<feature>.rs or <feature>_tests.rs and rename the other set. Constraint to respect: a module cannot have both tests.rs and tests/mod.rs — convert, don't duplicate. Verify with cargo check -p ryo-frontend --tests and the full workspace suite. Low priority; natural fit for the next test-heavy milestone's opening sweep.

---

### I-246 — Generate CodSpeed suite registration from suite manifests

**Severity:** Cleanup
**Area:** ci-benchmarks

**Files:** codspeed.yml, .github/workflows/codspeed.yml, benchmarks/*/suite.toml

**Summary:** Residue of the benchmark-runner centralization (per-suite `run_benchmarks.sh` scripts replaced by `benchmarks/run.py`), descoped by maintainer decision 2026-10-21: the centralized benchmark runner now owns per-suite manifests; CodSpeed registration (root codspeed.yml 12 exec entries + the same 12-binary AOT build list duplicated in both jobs of .github/workflows/codspeed.yml) should be generated from the same manifests. Mapping target: CodSpeed's current unified config schema (https://github.com/CodSpeedHQ/codspeed/blob/main/schemas/codspeed.schema.json) with per-target ids/options, not a regeneration of the legacy root codspeed.yml.

**Resolution:** Add an emit-codspeed mode to benchmarks/run.py driven by a codspeed flag in suite.toml; regenerate codspeed.yml and the workflow build list; verify byte-identical against the current 12-suite lists.

---

### I-248 — Benchmark runner hardening: surface failed compiler build, quote $ryo path

**Severity:** Correctness / Hygiene
**Area:** tooling

**Files:** benchmarks/run.py

**Summary:** resolve_ryo records built=False when the runner-triggered cargo build --release fails but the run continues (potentially benchmarking a stale target/release/ryo whose recorded version then mislabels the store); and $ryo is substituted unquoted into run/build/version strings, breaking on repo paths containing spaces.

**Resolution:** Raise/abort with cargo output when the auto-build fails; shlex.quote the ryo binary path at substitution points.

---

### I-249 — W0003's recommended fix is inexpressible; decide empty-view/empty-collection init syntax

**Severity:** Correctness / Hygiene
**Area:** ownership

**Files:** ryo-frontend/src/ownership (W0003 emission), docs/specification.md (eventual syntax decision)

**Summary:** RedundantMaterialize (W0003) fires when a str(...) copy 'never escapes and its source is never mutated' and recommends using the view directly. When the copy's purpose is TYPE CONVERSION (slice view -> owned str, e.g. int_str = str(s[start:dot]) into an str binding), following the advice is a compile error (E0012: a slice yields strview) — the recommendation is unreachable, a false positive for the materialize-where-owned-is-required pattern. The warning-free spellings today: keep str(...), or declare the binding strview end-to-end, which currently needs the noisy full-slice 'mut v = ""[:]' as the empty view. The empty-initializer syntax should be decided BEFORE slice[T]/list[T]/map[K,V] land so all view/collection types stay consistent. Options: (a) annotation-driven literal coercion 'mut v: strview = ""' (Rust/Swift style; minimal, literal-backed only), (b) context-typed builtin empty() (none-style precedent; uniform across collections; needs return-type-driven builtin resolution), (c) typed empty literals for collections (Pythonic, DX-consistent). Note M25's draft already uses constructor-style 'list[int]()'. The W0003 escape heuristic should also learn the conversion-purpose shape regardless of the syntax decision.

**Resolution:** Pending language-owner decision. The W0003 heuristic fix (recognize materialize-for-conversion) is independent of the syntax choice and can land first.

---

### I-252 — Extract the structural fuzzing harness into scripts

**Severity:** Cleanup
**Area:** tooling

**Files:** docs/guides/structure_aware_fuzzing.md, scripts/

**Summary:** The reusable standard-library harness is embedded as a large executable example in the guide. A script would be easier to run and test directly, while generated Ryo programs and campaign artifacts should remain outside the repository.

**Resolution:** Move the harness into a named scripts/ entry point, add standard-library unittest coverage for generation, process-tree timeouts, bounded streams, oracles, and manifests, and replace the long guide listing with usage instructions and a link.

---

### I-253 — Remove the nested catch-match compatibility form

**Severity:** Cleanup
**Area:** frontend-parser

**Files:** ryo-frontend/src/grammar/errors.rs, ryo-frontend/src/sema/match_.rs, docs/specification.md, ryo/tests/integration_errors.rs

**Summary:** The compatibility form 'expr catch as e: match e:' repeats the dispatch already provided by direct catch arms, adding syntax and ownership paths that make the preferred error-handling style less clear.

**Resolution:** As an explicitly approved language change, reject nested catch-as-match with guidance to use direct catch arms or an ordinary handler as appropriate. Migrate tests, examples, the specification, and the reference while retaining direct arms and module-qualified nominal error patterns.

---

### I-254 — Add a frontend-only ryo check command

**Severity:** Correctness / Hygiene
**Area:** driver-cli

**Files:** ryo/src/main.rs, ryo-driver/src/pipeline/mod.rs, ryo-driver/src/pipeline/build.rs, ryo/tests/integration_driver.rs

**Summary:** Users need a fast way to show errors and warnings without code generation, linking, or execution. Current run and build commands always proceed into backend work after frontend analysis.

**Resolution:** Add 'ryo check <file>' with parsing, astgen, sema, and ownership diagnostics but no CLIF, Zig, binary, or execution. Return zero with warnings and nonzero with errors, support inferred-signature inspection, test operation without Zig, and introduce shared frontend options if that removes repeated argument plumbing.

---

### I-255 — Warn when an inferred error set is empty

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** ryo-frontend/src/sema/error_inference.rs, ryo-frontend/src/sema/mod.rs, docs/specification.md, ryo/tests/error_empty_inference.rs

**Summary:** A finalized inferred '!T' signature with no errors can hide an unnecessarily broad API. The current contract accepts empty sets without a warning and exposes them only through --show-inferred-errors.

**Resolution:** As an explicitly approved diagnostics change, add a warning for finalized empty inferred sets with help to use the plain success return type instead. Update the specification, reference, and tests, while preserving successful compilation and exact inferred-signature inspection output.

---

### I-256 — Error-family definition rescans error entries per member

**Severity:** Cleanup
**Area:** sema

**Files:** ryo-frontend/src/astgen.rs, ryo-frontend/src/astgen/errors.rs

**Summary:** Family definition recovers each qualified member name by scanning the complete error-entry map once per member. This makes lowering quadratic in the number of family/error declarations and adds an avoidable expect on data already known during registration. The final namespace review deferred this because typical families are small, but pathological large families pay unnecessary compile-time cost.

**Resolution:** Retain ordered qualified member names alongside member TypeIds in the family registry, or maintain a TypeId-to-name index, and use that direct mapping during definition. Add a focused regression for declaration order and a large-family compile-time benchmark before and after the change.

---

### I-257 — File-length check scans nested worktree build artifacts

**Severity:** Correctness / Hygiene
**Area:** tooling

**Files:** scripts/check_file_length.sh

**Summary:** The standard file-length check fails on generated Cranelift Rust files under pre-existing nested .worktrees target directories. Those artifacts are not checkout sources and prevent the required CI-equivalent local check from giving a useful result on the maintainer machine. Branch sources were verified separately, but the standard command remains red without modifying user artifacts.

**Resolution:** Restrict the scan to tracked source files or explicitly exclude nested worktrees and all target/build-output directories while retaining the no-allowlist 2000-line rule for real Rust sources. Add a fixture with a nested worktree/target file and a tracked over-length source to prove generated files are ignored and real violations still fail.

---

### I-258 — Tree-sitter highlight lacks repository scope configuration

**Severity:** Cleanup
**Area:** tooling

**Files:** tree-sitter-ryo (sibling checkout): queries/highlights.scm, repository tree-sitter configuration

**Summary:** The high-level tree-sitter highlight command cannot select the Ryo grammar from the sibling checkout because no parser directories or language scope metadata are configured. Error-family captures were verified through direct query execution instead, but the normal high-level highlighting path remains unverified without adding user-global configuration.

**Resolution:** Add repository-local parser/scope configuration or document a supported self-contained highlight invocation, then verify the standard tree-sitter highlight command against examples/error_namespaces.ryo without changing user-global settings. Keep direct query checks as focused capture coverage.

---

### I-259 — Warn when error-union functions never return success

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** ryo-frontend/src/sema/, ryo-core/src/diag.rs, ryo-driver/src/pipeline/diagnostics.rs, ryo-frontend/src/sema/tests_errors.rs

**Summary:** A function with an explicit error-union return type can return only error values and never produce its declared success type. For example, fn read_line(mode: int) -> IoError!str returns IoError.Eof on one path and IoError.ReadFailed("read failed") on the other, so its str success type is unreachable. The compiler currently accepts this without a warning, even though it may indicate a missing success return.

**Resolution:** Add a conservative post-sema warning for locally provable failure-only functions. Require an explicit error-union return type, at least one value-producing return, every such return to be an error, and no successful fallthrough. Stay silent when returned calls, try expressions, or other control flow could produce success. Do not make this an error: failure-only APIs can be intentional. Document the diagnostic and add focused tests for all-error, successful, mixed, fallthrough, call, and try cases.

---

### I-284 — Introduce a compilation context with resolved declaration and binding identities

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** ryo-frontend/src/sema/expr/mod.rs:30; ryo-core/src/tir/wires.rs:19; ryo-core/src/flow/build.rs:251; ryo-core/src/types.rs:953; ryo-backend/src/codegen/binding_storage.rs:7

**Summary:** Sema checks local names but emits StringId reads and callees. Flow repeats lexical resolution, while backend slot tables require scope restoration. Nominal structs, enums, and errors also deduplicate by spelling alone. These representations cannot distinguish same-named declarations across modules or generic instances without conventions that every consumer must repeat.

**Resolution:** Introduce a compilation context that owns sources, module and declaration tables, and interned semantic types. Assign compilation-local DeclIds, body-local BindingIds, and SourceIds. Store resolved identities in typed reads, writes, and calls. Key nominal types by declaration identity and future generic instances by declaration plus type arguments. Derive backend symbols from declaration identity. Use names for lookup during resolution and for diagnostic labels afterward. Migrate backend storage to resolved places.

**State machine:** The compilation context owns identity allocation. Separate signature resolution from body resolution so recursive function signatures do not require completed bodies. Each resolution progresses through Unresolved -> Resolving -> Resolved or Failed. Publish only complete results. Guard reentrant resolution with dependency-kind checks and cycle diagnostics. Failed resolution returns an error result without publishing an executable body. Reject cross-context handles and invalidate dependent analysis when a body changes.

**Migration:** Architectural priority 1. Coordinate source ownership with I-288 and Sema-owned centralized semantic resolution. Establish identities before the Flow redesign in I-286. Then separate ownership passes in I-287 and physical lowering in I-293. Complete execution contexts in I-290 before task integration. Keep existing crate boundaries during this migration.

**Validation:** Test shadowed bindings, duplicate spellings in separate declaration environments, recursive signatures, failed dependencies, reentrant resolution, and cross-context rejection. Preserve current diagnostics and execution behavior. Future generic instantiation must distinguish argument sets without renaming source identifiers.

**Gate:** This proposal changes compiler identity and ownership of compiler data. It does not authorize new module syntax, generic syntax, or language semantics.

---

### I-286 — Make Flow a self-contained executable control-flow IR

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** ryo-core/src/flow.rs:193,356; ryo-core/src/tir.rs:474; ryo-frontend/src/ownership/walk.rs:1; ryo-backend/src/codegen/control.rs:1,478

**Summary:** Flow has explicit edges but consumers also require source-region metadata and ordered visits. Ownership dispatches structured region handlers. Codegen restores lexical slot tables at construct joins and restricts block coalescing to preserve that order. Boolean joins are recognized from their first TIR step. TIR additionally requires a single-parent forest. Inlining, shared values, and CFG simplification cannot operate on edges alone.

**Resolution:** Make Flow own typed operations with ValueId operands, storage places with projection paths, explicit control-flow edges, and source provenance. Ownership and codegen must consume Flow without consulting TIR. Lower loops into ordinary blocks and branches. Represent short-circuit and match results through explicit joins and edge arguments. Keep lexical structure as diagnostic metadata. Allow multiple uses of a computed value under verified availability rules. Preserve TIR for semantic analysis and inspection, but transfer all executable information across the lowering boundary.

**State machine:** A mutable builder produces an unverified body. Verification checks operand availability, types, place projections, edge arguments, and exactly one terminator per block. Publish an immutable verified body only on success. A transformation creates a new body version, invalidates affected analyses, and must pass verification before publication. A failed transformation leaves the previous body usable. Synthetic return and loop-exit edges must carry complete execution effects.

**Dependencies:** Architectural priority 2, after resolved identities in I-284 and coordinated with Sema-owned centralized semantic resolution. Coordinate ownership consumers with I-287. Complete the execution contract before general CFG rewrites or the inlining work in I-217 depend on it.

**Validation:** Test equivalent execution after block renumbering, edge splitting, and supported CFG simplification. Cover nested loops, short-circuit expressions, match joins, early returns, try propagation, break, and continue. Reject unavailable operands and incompatible join arguments. No executable branch or storage scope may depend on source-region visitation order.

---

### I-287 — Separate ownership analysis, cleanup elaboration, and cleanup optimization

**Severity:** Correctness / Hygiene
**Area:** ownership

**Files:** ryo-core/src/ownership.rs:51; ryo-core/src/flow/cleanup.rs:43; ryo-core/src/flow/inspect.rs:13; ryo-backend/src/codegen/decls.rs:238; ryo-backend/src/codegen/structs.rs:714

**Summary:** Cleanup remains distributed across DropOps, whole-binding and field replacement tables, promotion records, and consuming-concat selections. Backend branches decide which replacement release fires. CleanupPlan resolves only part of this protocol, and the Flow dump omits field replacement and concat-consumption decisions. A new backend or ownership optimization must reproduce these interactions.

**Resolution:** Use three explicit passes over Flow. Ownership analysis computes initialization, ownership, and borrow facts on blocks and edges, with diagnostics but no destruction schedule. Cleanup elaboration inserts explicit drops, transfers, replacement releases, and promotion cleanup into Flow. Cleanup optimization removes redundant actions or selects consuming operations while preserving the elaborated contract. Validators, dumps, and backend emission consume that same executable representation. Remove backend decisions about whether an ownership release is required.

**State machine:** Track initialization and ownership separately from active loans, keyed by places and projection paths. Moves consume initialized places. Replacement evaluates the new value in language order, discharges the old obligation, and installs the new value. Use predecessor joins and a worklist for loops. Keep return, break, continue, and backedge effects distinct. Where path joins cannot prove initialization, elaborate conditional cleanup. Publish cleanup only after convergence and verification. Failed analysis preserves diagnostics but cannot publish executable cleanup. Optimizations invalidate and repeat affected verification.

**Dependencies:** Architectural priority 3, following the place and edge contracts in I-286. Adapt the existing path validator to explicit Flow actions. Keep whole-aggregate ownership as the initial policy, with projected places available for later extensions.

**Validation:** Test every exit path, nested loops, zero iterations, error propagation, consume-then-rebind, field replacement, borrowed views, promotion lifetimes, and failed convergence. Verify elaborated Flow before and after optimization. Compare optimized and unoptimized execution and require the same transfer and destruction obligations on each path.

**Gate:** Preserve current language rules. Partial moves, disjoint field borrows, and new borrow behavior require separate language-design approval. Representation support does not enable those features.

---

### I-288 — Add source-file identity to spans before multi-file compilation

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** ryo-core/src/span.rs:8; ryo-core/src/diag.rs:33; ryo-driver/src/pipeline/diagnostics.rs:49,125; ryo-core/src/tir.rs:488

**Summary:** Span contains only start and end byte offsets. The renderer receives one source string and filename and applies that filename to every diagnostic note. TIR and Flow retain offsets, but cannot identify an imported declaration or a generic definition in another file. Backend emission does not attach source locations to CLIF.

**Resolution:** Make source storage part of the compilation context in I-284. Add SourceId to spans and resolve diagnostic labels through a source database. Preserve definition and call-site provenance through typed analysis, instantiation, Flow, and physical lowering. Mark synthetic operations explicitly and associate them with their originating source operation. Keep source identity independent of filenames used for display. Attach CLIF source locations when implementing debug information.

**State machine:** Source registration assigns an identity to an immutable source revision. IR and diagnostics refer to that revision for their lifetime. Replacing source text creates a new revision rather than reinterpreting old offsets. Keep referenced revisions alive until dependent artifacts are discarded.

**Validation:** Test diagnostics with primary and secondary labels in different files, Unicode offsets, synthetic operations, and stale-source revision rejection. Verify provenance survives body duplication and lowering without adding new language features.

---

### I-289 — Define typed runtime identities and ABI contracts for physical lowering

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** ryo-backend/src/codegen/expr/mod.rs:549; ryo-backend/src/codegen/jit.rs:16; ryo-core/src/builtins.rs; runtime/src/lib.rs

**Summary:** Runtime imports accept a symbol string and caller-supplied parameter/result types. The import cache is keyed only by name and ignores supplied types after the first declaration. JIT registration separately erases Rust function signatures to addresses. The shared builtin registry describes language-level behavior, not the complete native ABI, so signature drift can survive Rust type checking.

**Resolution:** Give runtime operations typed RuntimeFn identities and canonical ABI descriptions. Physical lowering in I-293 converts these operations into target-specific signatures and calls. Derive imports and JIT symbol registration from the same operation catalog. Include integer widths, calling convention, out-pointer placement, and ownership effects. Verify the Rust exports with typed function-pointer assertions. Eliminate caller-supplied signature reconstruction and string-based runtime dispatch from instruction emitters.

**State machine:** A runtime operation resolves to a signature for one target and layout context before use. Cached imports must match that signature. Reject missing symbols, incompatible signatures, and mismatched runtime layouts before publishing executable code. Changing an ABI description invalidates dependent physical artifacts.

**Dependencies:** Part of I-293. Coordinate execution-context parameters with I-290 and runtime archive consistency with I-291. Preserve current supported runtime behavior and the separate language-FFI approval gate in I-237.

**Validation:** Test every runtime declaration against its canonical signature. Exercise out-pointer producers, scalar returns, non-returning calls, allocation, destruction, and context access through JIT and AOT. Add negative tests for conflicting cached signatures and incompatible runtime layout versions.

---

### I-290 — Introduce explicit execution and task contexts with owned lifecycles

**Severity:** Correctness / Hygiene
**Area:** runtime

**Files:** runtime/src/lib.rs:392,407; ryo-backend/src/codegen/arith.rs:364; ryo-backend/src/codegen/jit.rs:97

**Summary:** ryo_rt_init records the main stack limit in one process-global atomic. Generated recursive-call checks load that global directly. This is valid for the current single-stack execution model, but a task switch or concurrent hosted execution changes the relevant stack without changing the compiled contract. Green threads are not implemented in the production runtime yet.

**Resolution:** Introduce an execution context that owns argument storage, host runtime policy, and the current task context. Each task context owns its stack bounds and scheduler-visible state. Generated code accesses context state through the typed runtime ABI, instead of process-wide globals. Keep compilation artifacts independent of mutable execution state. Implement one execution and one native stack first. Integrate scheduling later against this context contract. Reconcile the process-argument isolation work in I-201 with this ownership model.

**State machine:** Execution progresses through Created -> Entered -> Exited, with failed entry releasing provisional resources. Future task states are Ready -> Running -> Suspended or Completed; a suspended task returns through Ready before another dispatch. Only one worker may own a Running task. Context installation saves the previous context and restores it on nested exit or recoverable failure. Switching publishes the selected task and its stack bounds together before generated code resumes. Do not release a suspended stack or its context while saved frames can resume. On failure, discharge runtime-owned resources according to the existing failure policy; do not introduce language unwinding implicitly.

**Dependencies:** Architectural priority 5. Define context access in I-289 and I-293. Complete the lifecycle before green-thread integration or concurrent hosted execution. This issue owns the common context architecture; I-201 retains the concrete argument-lifetime and host-policy checks.

**Validation:** Test sequential and nested hosted entry, failed initialization, context restoration, argument lifetime, and current-stack bounds. Before enabling task execution, test repeated suspend/resume, stack changes, completion, and rejection of concurrent dispatch of one task. Include concurrent isolated executions when supported.

**Gate:** The initial implementation retains current language behavior. New scheduling, cancellation, panic, or host capability semantics require explicit language-design review. Do not treat context infrastructure as authorization to ship those features.

---

### I-291 — Track all inputs of the nested runtime archive build

**Severity:** Correctness / Hygiene
**Area:** tooling

**Files:** build-support/src/lib.rs:37; ryo-backend/build.rs:12; ryo/build.rs:9; ryo/tests/common/runner.rs:5

**Summary:** Both build scripts invoke a separate cargo rustc build and hash its archive. Their explicit rerun inputs include runtime/src, the archive, and RYO_RUNTIME_LIB, but omit runtime/Cargo.toml and Cargo.lock. A runtime dependency or feature change can therefore rebuild the JIT-linked rlib without refreshing the embedded AOT archive. Nested cargo commands also assume the inherited working directory identifies this workspace.

**Resolution:** Watch runtime and workspace manifests, Cargo.lock, and relevant configuration used by the nested build. Set the nested command workspace explicitly with current_dir or manifest-path. Keep the separate target directory to avoid Cargo lock deadlock. Make the backend own archive preparation and expose the path needed by integration tests instead of repeating the build and hash in the CLI.

---

### I-292 — Test complete IR contracts and release-mode cleanup behavior

**Severity:** Correctness / Hygiene
**Area:** ci-benchmarks

**Files:** ryo-core/src/flow/inspect.rs:13; ryo-driver/src/pipeline/options.rs:3; ryo-frontend/src/ownership/cleanup.rs:663; .github/workflows/ci.yml:83

**Summary:** UIR, TIR, and combined Flow/cleanup dumps exist, but Flow inspection requires a cleanup sidecar and the dump does not cover every cleanup table. CI runs workspace tests in debug mode and only TIR sentinel tests in release mode. Thus release-specific ownership publication and backend preparation do not receive the same end-to-end coverage. Existing structural and cleanup corruption tests should be retained.

**Resolution:** Make every publication boundary inspectable: unresolved UIR, resolved TIR, verified Flow, cleanup-elaborated Flow, optimized cleanup, and physical ABI lowering. Snapshot complete representations for a small corpus of boundary programs. Compare old and new execution during migration, including optimized and unoptimized cleanup. Add normalized diagnostic fixtures with source identities, spans, and notes. Run selected ownership and error-propagation programs through release JIT and AOT. Keep existing corruption tests and Valgrind checks for generated memory accesses.

**Contract tests:** Exercise failed publication, stale artifact versions, wrong target contexts, unavailable operands, incompatible edge arguments, and incomplete cleanup. Add transformation tests for block renumbering and edge splitting. Cover nested loops, early returns, error propagation, break, continue, projections, and replacement. Test tiny inputs and scaling inputs on the same runner type to detect fixed setup and growth costs.

**Dependencies:** Acceptance coverage for declaration and source identities, Sema-owned resolution, self-contained Flow, separated ownership and cleanup, physical ABI lowering, and execution/task contexts. Add tests alongside each migrated boundary rather than waiting for the complete architecture. Test-harness changes do not alter compiler execution states.

---

### I-293 — Separate semantic types from target layout and ABI lowering

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** ryo-core/src/types.rs:980,1239; ryo-core/src/types/errors.rs; ryo-backend/src/codegen/abi.rs:52; ryo-backend/src/codegen/errors.rs:80; ryo-backend/src/codegen/expr/mod.rs:549

**Summary:** InternPool stores semantic type identity together with sizes, alignment, and field offsets. Backend emitters mix representation lowering, runtime call selection, and language decisions with Cranelift emission. LoweredAbi centralizes user-function signatures, but its representation depends on Cranelift types. A second backend must repeat decisions that should be shared, and target changes can reuse assumptions from the semantic pool.

**Resolution:** Keep semantic fields, variants, ownership properties, and error-set membership in Core. Move sizes, alignment, offsets, and calling conventions into a target-specific layout context. Lower verified Flow with explicit cleanup into physical operations before Cranelift emission. Resolve aggregate and error-union representations, hidden return pointers, argument passing, and typed runtime calls at that boundary. Move language decisions such as error-message field selection into typed analysis. Reuse existing crates initially.

**State machine:** Semantic types resolve independently of target layout. Layout requests progress through Uncomputed -> Computing -> Complete or Failed within one target context. Guard recursive layout requests and publish no partial layouts. ABI preparation accepts only concrete types and verified Flow with complete cleanup. Publish immutable physical bodies tagged with the target, layout context, and source body version. Reject reuse after those inputs change. Failed lowering leaves the semantic body available for diagnostics or another target.

**Dependencies:** Architectural priority 4. Coordinate semantic type ownership with Sema-owned centralized resolution, executable Flow with I-286, cleanup with I-287, and runtime operations with I-289. Preserve and extend the shared user-function ABI logic. I-076 remains the concrete fat-layout compatibility check, and I-237 owns approval of language-visible FFI contracts.

**Validation:** Test sizes, alignment, offsets, argument passing, and return mechanisms against runtime storage on supported targets. Cover nested aggregates, every error-union alternative, borrowed and moved arguments, inout writeback, and hidden return pointers. Reject mismatched target contexts. Compare JIT and AOT execution and snapshot physical lowering independently of Cranelift emission.

**Gate:** Preserve existing supported layouts and language behavior during extraction. New targets or language-visible representation and FFI changes require their existing approval and conformance gates.

---

### I-294 — Track ownership through conditional moves and replacements

**Severity:** Correctness / Hygiene
**Area:** ownership

**Files:** ryo-frontend/src/ownership/walk/cascades.rs; ryo-frontend/src/ownership/exit_frees.rs; ryo-frontend/src/ownership/cleanup_validation/events.rs

**Summary:** A nested conditional that moves a heap-backed local into an outer binding can fail cleanup validation. For example, declare a mutable string, read it, then assign a second owned string to it inside two nested if statements. Leave the destination unread after the assignment. Reseat cleanup can associate the replacement with the source home, and the path validator treats binding moves as staying inside a single ownership group even when the groups differ. Validation also fails when one arm replaces a value and the other arm moves it into a call only on a nested path. The path that skips the call still needs to release the original value.

**Resolution:** Track the current owner on each incoming edge. For an owned assignment, record the source and destination explicitly. Retire the source obligation and install the destination obligation after releasing any displaced value. Preserve the original obligation on paths that skip the move and the replacement. Validate transfers and releases against the same Flow actions. Test each combination with heap-backed strings and cover early exits. Coordinate this change with I-287.

---

### I-295 — Carry an explicit entry DeclId through backend compilation

**Severity:** Correctness / Hygiene
**Area:** codegen

**Files:** ryo-backend/src/codegen/mod.rs:587; ryo-driver/src/pipeline/run.rs:65; ryo-driver/src/pipeline/build.rs:78; ryo-frontend/src/pipeline.rs:218

**Summary:** Backend entry selection currently chooses the first TIR body whose compatibility name is main. Real source rejects duplicate function names, so this is limited to synthetic/raw artifacts today, but body order can select an unintended hosted entry and future modules make the ambiguity architectural.

**Resolution:** Add an explicit optional entry DeclId to the backend compilation input and have drivers supply it through the validated frontend transition. Validate that an execution build has exactly one entry, that its declaration and body are present in the same context and batch, and that only that body receives the hosted main ABI and exported main symbol. Keep dump-only compilation entry-optional and emit local declaration-derived symbols for all other same-named bodies. State machine: absent entry for inspection, present and validated for execution, or rejected for missing, duplicate, foreign-context, or missing-body identities; failed validation must not reach declaration or publication. Preserve first-wins behavior until callers migrate. Add reordered same-name JIT/AOT tests plus missing, duplicate, foreign-context, and absent-entry rejection coverage. Do not add module syntax or language semantics.

---

### I-296 — Unify language builtin definitions and route builtin calls through shared checking

**Severity:** Correctness / Hygiene
**Area:** sema

**Files:** ryo-core/src/builtins.rs, ryo-frontend/src/builtins.rs, ryo-frontend/src/sema/builtins.rs, ryo-backend/src/codegen/mod.rs, ryo-backend/src/codegen/jit.rs

**Summary:** Language builtins are fragmented across five tables and string-keyed lookups: BUILTINS and ABI_CALLEES in ryo-core (where ABI_CALLEES omits parameter types and modes), BuiltinNameIds in ryo-frontend, custom handlers in sema/builtins.rs (emit_builtin_call), CodegenNameIds and CODEGEN_INLINED_BUILTINS in ryo-backend, and runtime_symbols in JIT setup. Builtin call checking bypasses check_call and duplicates mode/argument handling, causing ownership bugs such as skipping ToView coercion on str_push.

**Resolution:** Define a single canonical builtin specification table in ryo-core carrying parameter types, parameter modes, return type, and lowering kind (intrinsic vs runtime ABI symbol). Derive frontend and backend builtin IDs from that table without string re-matching, and route builtin type checking and ownership mode coercions through the shared call checker instead of parallel per-builtin branches.

---

### I-297 — Eliminate parser casing heuristics and mid-Sema AST mutation for names and variants

**Severity:** Correctness / Hygiene
**Area:** frontend-parser

**Files:** ryo-frontend/src/grammar.rs, ryo-frontend/src/grammar/errors.rs, ryo-frontend/src/grammar/enums.rs, ryo-frontend/src/sema/expr/candidates.rs

**Summary:** The parser uses ASCII uppercase heuristics (type_name_ident, postfix_head_enum, is_uppercase_name) to decide syntax categories during parsing, misclassifying lowercase enum or error names. To compensate, sema/expr/candidates.rs runs fallback variant/error resolution and mutates prior AST/sema state in place (such as setting sema.call_arg_refs on callee-like nodes during resolution).

**Resolution:** Parse paths, member accesses, and qualified constructions uniformly into casing-neutral AST nodes regardless of identifier case. Defer variant, error, type, and function disambiguation cleanly to semantic resolution without mutating upstream parse artifacts or AST tables mid-pass.

---

### I-298 — Deduplicate deep expression-walker state machines across compiler passes

**Severity:** Cleanup
**Area:** core-ir

**Files:** ryo-frontend/src/astgen/expr.rs, ryo-frontend/src/sema/expr/walker.rs, ryo-core/src/flow/build.rs, ryo-backend/src/codegen/expr/walker.rs, ryo/src/main.rs

**Summary:** Four compiler stages (AstGen, Sema, Flow building, and Cranelift codegen) implement separate hybrid recursive plus explicit work-stack expression walkers to avoid call-stack overflow on deep expressions, alongside an explicit 32 MiB CLI worker thread stack in ryo/src/main.rs. Structural expression changes require synchronized updates across four independent state machines.

**Resolution:** Extract a shared iterative post-order/frame traversal utility in ryo-core for expression trees or migrate stages onto flat SSA/Flow blocks where deep expression nesting is flattened once at lowering time, reducing duplicated stack-machine boilerplate and reliance on an oversized CLI thread stack.

---

### I-299 — Decouple whole-program UIR, positional sidecars, and single-writer type pool for incremental and parallel compilation

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** ryo-core/src/uir.rs, ryo-core/src/ownership.rs, ryo-core/src/types.rs, ryo-frontend/src/sema/mod.rs, ryo-backend/src/codegen/input.rs

**Summary:** Compiler passes operate on a whole-program UIR arena, pass OwnershipSidecar.functions positionally aligned by slice index alongside TIR and Flow bodies, and hold exclusive mutable access to InternPool inside Sema expression checking. These global index-coupled structures prevent per-module or per-function parallel analysis and fine-grained incremental invalidation.

**Resolution:** Partition compilation inputs into per-module/per-declaration units keyed by DeclId, replace positionally aligned sidecar vectors with DeclId-keyed immutable artifacts verified at phase boundaries, and split signature/type registration from read-mostly per-body analysis with local type-query caches or concurrent interning.

---

### I-300 — Add inference-variable and callable representations to InternPool and TIR before generics or closures

**Severity:** Correctness / Hygiene
**Area:** core-ir

**Files:** ryo-core/src/types.rs, ryo-core/src/types/errors.rs, ryo-core/src/tir.rs, ryo-frontend/src/sema/mod.rs, ryo-frontend/src/sema/error_inference.rs

**Summary:** Aside from `Tag::InferredErrorUnion` (`TypeKind::InferredErrorUnion`), a single-purpose placeholder created by `inferred_error_union` (`ryo-core/src/types/errors.rs`) for unresolved inferred error-union return types (`!T`) during `sema/error_inference.rs`, `InternPool` (`Tag`) and `TirTag` model only concrete, monomorphic constructs with no general type inference variables, type parameters, constraint predicates, function/closure value types, or indirect-call operations. Supporting polymorphic generics, closures, or trait/interface bounds later would require rewriting both semantic type representation and every TIR consumer alongside reconciling that bespoke placeholder.

**Resolution:** Keep ground concrete types intact while extending `InternPool` and TIR to distinguish polymorphic type parameters, general inference variables, and first-class callable signatures cleanly from monomorphized concrete types consumed by Flow and physical lowering, explicitly reconciling or unifying the existing `InferredErrorUnion` mechanism (`inferred_error_union` / `InferenceState`) with that inference model. Gate any surface generic or closure syntax behind explicit language-design approval.

---

### I-301 — Move target-independent range-guard elision out of Cranelift codegen onto Flow

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/src/codegen/ranges.rs, ryo-core/src/flow.rs

**Summary:** Range-guard elision in ryo-backend/src/codegen/ranges.rs executes inside the Cranelift backend pass rather than as an IR analysis/rewrite over Flow. Any non-Cranelift backend (interpreter, WASM, or LLVM) would lose those elisions or have to reimplement value-range tracking.

**Resolution:** Express checked range operations and elision facts directly in Flow once Flow is self-contained (I-286), running range-guard elimination as a backend-agnostic IR optimization pass before target codegen.

---

### I-302 — Decouple backend tests from frontend and unify backend errors with compiler diagnostics

**Severity:** Cleanup
**Area:** codegen

**Files:** ryo-backend/Cargo.toml, ryo-backend/src/codegen/mod.rs, ryo-frontend/src/pipeline.rs, ryo-core/src/errors.rs, ryo-core/src/diag.rs

**Summary:** ryo-backend takes ryo-frontend as a dev-dependency so its clif tests parse and type-check full Ryo source rather than exercising backend inputs constructed directly from ryo-core IR, and backend failures return CodegenError(String) rather than structured DiagCode diagnostics.

**Resolution:** Provide minimal ryo-core IR builders/fixtures so backend CLIF and ABI tests execute without depending on ryo-frontend, and route backend compilation failures through structured compiler error/diagnostic codes.

---

### I-303 — Reduce compatibility traversal costs and the CodSpeed regression

**Severity:** Correctness / Hygiene
**Area:** ci-benchmarks

**Files:** ryo-core/src/types.rs; ryo-core/src/types/errors.rs; ryo-backend/src/codegen/abi.rs; benchmarks/

**Summary:** The nominal-identity migration on e1b1dbd leaves CodSpeed Performance Analysis failing. Iterative compatibility and join traversals avoid stack overflow, but shared anonymous-struct graphs revisit identical type pairs exponentially. Memoization and regression reduction were deliberately deferred while correctness and structural migration work took priority.

**Resolution:** Add per-traversal pair memoization for InternPool::compatible, InternPool::join_compatible, and backend same_abi, caching only completed results and preserving None for conflicts. Add shared-child and deep-graph A/B benchmarks against main, then investigate and reduce the measured CodSpeed regression without changing identity, layout, or validation semantics.

---

## Cross-References

- Roadmap: [docs/dev/implementation_roadmap.md](docs/dev/implementation_roadmap.md)
- Spec: [docs/specification.md](docs/specification.md)
- Phase plan: [docs/dev/architectural_fixes/pipeline_alignment.md](docs/dev/architectural_fixes/pipeline_alignment.md)

---

---

---

---

---

---

---

---

---

---

<!-- issue-id high-water: 303 -->
