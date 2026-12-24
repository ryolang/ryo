//! Fresh-depth audit checklist:
//! - `sema/expr/mod.rs`, `methods.rs`, `operators.rs`: nested operands.
//! - `sema/call.rs`, `errors.rs`, `match_.rs`: nested operands and scoped bodies.
//! - `sema/stmt.rs`: statement roots and nested expression statements.
//! - `codegen/expr/mod.rs`, `fat_slot.rs`, `builtins.rs`: nested value evaluation.
//! - `codegen/structs.rs`, `match_.rs`, `control.rs`: aggregates and Flow barriers.
//! - `codegen/mod.rs`, `decls.rs`: statement/declaration roots.

use super::super::preparation::SemaPreparation;
use super::super::tests::{RunOk, run, run_with_errors, tir_named};
use super::super::{DeclId, FuncCtx, Scope};
use super::walker::with_expr_limit;
use super::{NeverMode, SemaExprContext, analyze_expr_with};
use ryo_core::diag::{Diag, DiagCode, DiagSink};
use ryo_core::tir::{Tir, TirBuilder, TirData, TirTag};
use ryo_core::types::InternPool;
use ryo_core::uir::{InstRef, InstTag, Span, Uir, UirBuilder};
use std::path::Path;
use std::process::Command;

const DEEP_REPRO_CHILD: &str = "RYO_DEEP_EXPR_REPRO_CHILD";

fn finish_body(mut builder: UirBuilder, pool: &mut InternPool, root: InstRef) -> Uir {
    let name = pool.intern_str("test");
    let return_type = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
    builder.add_function(name, vec![], Some(return_type), &[root], Span::EMPTY);
    builder.finish().with_layout_context(pool)
}

fn test_func_ctx<'a>(
    uir: &'a Uir,
    map: &'a ryo_core::uir::UirBodyMap,
    pool: &mut InternPool,
) -> FuncCtx<'a> {
    let return_type = pool.int();
    let name = pool.intern_str("test");
    FuncCtx::new(
        DeclId::NONE,
        map.body(uir, 0).unwrap(),
        TirBuilder::new(name, vec![], return_type, Span::EMPTY),
    )
}

fn shared_binop_dag(tag: InstTag, lhs: i64, rhs: i64) -> (Uir, InternPool, InstRef, InstRef) {
    let mut builder = UirBuilder::new();
    let lhs = builder.int_literal(lhs, Span::EMPTY);
    let rhs = builder.int_literal(rhs, Span::EMPTY);
    let shared = builder.binary(tag, lhs, rhs, Span::EMPTY);
    let root = builder.binary(InstTag::Add, shared, shared, Span::EMPTY);
    let mut pool = InternPool::new();
    let uir = finish_body(builder, &mut pool, root);
    (uir, pool, root, shared)
}

#[test]
fn shared_division_by_zero_is_scoped_to_analysis_root() {
    for limit in [64, 0] {
        let (uir, mut pool, root, shared) = shared_binop_dag(InstTag::Div, 1, 0);
        let map = uir.compute_body_map().unwrap();
        let mut fcx = test_func_ctx(&uir, &map, &mut pool);
        let scope = Scope::new(fcx.next_scope());
        let mut sink = DiagSink::new();
        let mut context = ryo_core::compilation::CompilationContext::new();
        let mut sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            Path::new("<test>"),
            &mut context,
        );
        with_expr_limit(limit, || {
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                root,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            assert_eq!(sema.sink.error_count(), 1, "limit {limit}");
            assert!(
                fcx.get(shared).is_none(),
                "shared early error remained cached at limit {limit}"
            );
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                shared,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            assert_eq!(sema.sink.error_count(), 2, "limit {limit}");
            assert!(fcx.get(shared).is_none(), "limit {limit}");
        });
        drop(sema);
        let diags = sink.into_diags();
        assert_eq!(diags.len(), 2, "limit {limit}: {diags:?}");
        assert!(
            diags
                .iter()
                .all(|diag| diag.code == DiagCode::DivisionByZero),
            "limit {limit}: {diags:?}"
        );
    }
}

#[test]
fn later_body_rollback_clears_only_mapped_error() {
    for limit in [64, 0] {
        let mut builder = UirBuilder::new();
        let first_stmt = builder.return_void(Span::EMPTY);
        let lhs = builder.int_literal(1, Span::EMPTY);
        let rhs = builder.int_literal(0, Span::EMPTY);
        let shared = builder.binary(InstTag::Div, lhs, rhs, Span::EMPTY);
        let root = builder.binary(InstTag::Add, shared, shared, Span::EMPTY);
        let mut pool = InternPool::new();
        let first = pool.intern_str("first");
        builder.add_function(first, vec![], None, &[first_stmt], Span::EMPTY);
        let second = pool.intern_str("second");
        let return_type = builder.type_name(pool.intern_str("int"), false, Span::EMPTY);
        builder.add_function(second, vec![], Some(return_type), &[root], Span::EMPTY);
        let uir = builder.finish().with_layout_context(&pool);
        let map = uir.compute_body_map().unwrap();
        assert!(shared.index() >= map.instructions(1).len());

        let mut fcx = FuncCtx::new(
            DeclId::NONE,
            map.body(&uir, 1).unwrap(),
            TirBuilder::new(second, vec![], pool.int(), Span::EMPTY),
        );
        let scope = Scope::new(fcx.next_scope());
        let mut sink = DiagSink::new();
        let mut context = ryo_core::compilation::CompilationContext::new();
        let mut sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            Path::new("<test>"),
            &mut context,
        );
        with_expr_limit(limit, || {
            let result = analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                root,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            assert_eq!(sema.sink.error_count(), 1, "limit {limit}");
            assert!(fcx.get(shared).is_none(), "limit {limit}");
            assert_eq!(fcx.get(root), Some(result), "limit {limit}");
        });
        drop(sema);
        let diags = sink.into_diags();
        assert_eq!(diags.len(), 1, "limit {limit}: {diags:?}");
        assert_eq!(diags[0].code, DiagCode::DivisionByZero, "limit {limit}");
    }
}

#[test]
fn shared_constant_overflow_is_scoped_to_analysis_root() {
    for limit in [64, 0] {
        let (uir, mut pool, root, shared) = shared_binop_dag(InstTag::Add, i64::MAX, 1);
        let map = uir.compute_body_map().unwrap();
        let mut fcx = test_func_ctx(&uir, &map, &mut pool);
        let scope = Scope::new(fcx.next_scope());
        let mut sink = DiagSink::new();
        let mut context = ryo_core::compilation::CompilationContext::new();
        let mut sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            Path::new("<test>"),
            &mut context,
        );
        with_expr_limit(limit, || {
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                root,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            assert_eq!(sema.sink.error_count(), 1, "limit {limit}");
            assert!(
                fcx.get(shared).is_none(),
                "shared early error remained cached at limit {limit}"
            );
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                shared,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            assert_eq!(sema.sink.error_count(), 2, "limit {limit}");
            assert!(fcx.get(shared).is_none(), "limit {limit}");
        });
        drop(sema);
        let diags = sink.into_diags();
        assert_eq!(diags.len(), 2, "limit {limit}: {diags:?}");
        assert!(
            diags
                .iter()
                .all(|diag| diag.code == DiagCode::ConstEvalFailure),
            "limit {limit}: {diags:?}"
        );
    }
}

#[test]
fn nested_machine_rollback_preserves_outer_early_errors() {
    let mut builder = UirBuilder::new();
    let one = builder.int_literal(1, Span::EMPTY);
    let zero = builder.int_literal(0, Span::EMPTY);
    let shared = builder.binary(InstTag::Div, one, zero, Span::EMPTY);
    let rhs = builder.binary(InstTag::Add, one, shared, Span::EMPTY);
    let root = builder.binary(InstTag::Add, shared, rhs, Span::EMPTY);
    let mut pool = InternPool::new();
    let uir = finish_body(builder, &mut pool, root);
    let map = uir.compute_body_map().unwrap();
    let mut fcx = test_func_ctx(&uir, &map, &mut pool);
    let scope = Scope::new(fcx.next_scope());
    let mut sink = DiagSink::new();
    let mut context = ryo_core::compilation::CompilationContext::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("<test>"),
        &mut context,
    );
    with_expr_limit(1, || {
        super::walker::reset_machine_call_count();
        analyze_expr_with(
            &mut sema,
            &mut fcx,
            &scope,
            root,
            NeverMode::Reject,
            SemaExprContext::root(),
        );
        assert_eq!(super::walker::machine_call_count(), 1);
        assert_eq!(sema.sink.error_count(), 1);
        assert!(fcx.get(shared).is_none());
        analyze_expr_with(
            &mut sema,
            &mut fcx,
            &scope,
            shared,
            NeverMode::Reject,
            SemaExprContext::root(),
        );
        assert_eq!(sema.sink.error_count(), 2);
        assert!(fcx.get(shared).is_none());
    });
    drop(sema);
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(
        diags
            .iter()
            .all(|diag| diag.code == DiagCode::DivisionByZero),
        "{diags:?}"
    );
}

#[test]
fn nested_machine_early_error_root_is_scoped_to_expression_root() {
    let mut builder = UirBuilder::new();
    let one = builder.int_literal(1, Span::EMPTY);
    let zero = builder.int_literal(0, Span::EMPTY);
    let nested = builder.binary(InstTag::Div, one, zero, Span::EMPTY);
    let root = builder.binary(InstTag::Add, one, nested, Span::EMPTY);
    let mut pool = InternPool::new();
    let uir = finish_body(builder, &mut pool, root);
    let map = uir.compute_body_map().unwrap();
    let mut fcx = test_func_ctx(&uir, &map, &mut pool);
    let scope = Scope::new(fcx.next_scope());
    let mut sink = DiagSink::new();
    let mut context = ryo_core::compilation::CompilationContext::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("<test>"),
        &mut context,
    );
    with_expr_limit(1, || {
        super::walker::reset_machine_call_count();
        analyze_expr_with(
            &mut sema,
            &mut fcx,
            &scope,
            root,
            NeverMode::Reject,
            SemaExprContext::root(),
        );
        assert_eq!(super::walker::machine_call_count(), 1);
        assert_eq!(sema.sink.error_count(), 1);
        assert!(fcx.get(nested).is_none());
        analyze_expr_with(
            &mut sema,
            &mut fcx,
            &scope,
            nested,
            NeverMode::Reject,
            SemaExprContext::root(),
        );
        assert_eq!(sema.sink.error_count(), 2);
        assert!(fcx.get(nested).is_none());
    });
    drop(sema);
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(
        diags
            .iter()
            .all(|diag| diag.code == DiagCode::DivisionByZero),
        "{diags:?}"
    );
}

#[test]
fn statement_root_removes_early_error_before_direct_reanalysis() {
    let mut builder = UirBuilder::new();
    let one = builder.int_literal(1, Span::EMPTY);
    let zero = builder.int_literal(0, Span::EMPTY);
    let expression = builder.binary(InstTag::Div, one, zero, Span::EMPTY);
    let statement = builder.unary(InstTag::Return, expression, Span::EMPTY);
    let mut pool = InternPool::new();
    let uir = finish_body(builder, &mut pool, statement);
    let map = uir.compute_body_map().unwrap();
    let mut fcx = test_func_ctx(&uir, &map, &mut pool);
    let mut scope = Scope::new(fcx.next_scope());
    let mut sink = DiagSink::new();
    let mut context = ryo_core::compilation::CompilationContext::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("<test>"),
        &mut context,
    );
    super::super::analyze_stmt(&mut sema, &mut fcx, &mut scope, statement);
    assert_eq!(sema.sink.error_count(), 1);
    assert!(fcx.get(expression).is_none());
    analyze_expr_with(
        &mut sema,
        &mut fcx,
        &scope,
        expression,
        NeverMode::Reject,
        SemaExprContext::root(),
    );
    assert_eq!(sema.sink.error_count(), 2);
    assert!(fcx.get(expression).is_none());
    drop(sema);
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(
        diags
            .iter()
            .all(|diag| diag.code == DiagCode::DivisionByZero),
        "{diags:?}"
    );
}

#[test]
fn successful_binop_result_stays_memoized() {
    for limit in [64, 0] {
        let (uir, mut pool, _root, shared) = shared_binop_dag(InstTag::Add, 1, 2);
        let map = uir.compute_body_map().unwrap();
        let mut fcx = test_func_ctx(&uir, &map, &mut pool);
        let scope = Scope::new(fcx.next_scope());
        let mut sink = DiagSink::new();
        let mut context = ryo_core::compilation::CompilationContext::new();
        let mut sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            Path::new("<test>"),
            &mut context,
        );
        let first = with_expr_limit(limit, || {
            let first = analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                shared,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            let second = analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                shared,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
            assert_eq!(first, second, "limit {limit}");
            assert!(fcx.get(shared).is_some(), "limit {limit}");
            first
        });
        assert_eq!(sema.sink.error_count(), 0, "limit {limit}");
        let tir = fcx.builder.finish(&[first]);
        assert_eq!(tir.instructions.len(), 4, "limit {limit}");
        drop(sema);
        assert!(sink.into_diags().is_empty(), "limit {limit}");
    }
}

struct DeepExpr;

impl DeepExpr {
    fn program(expr: String) -> String {
        format!("fn id(x: int) -> int:\n\treturn x\n\nfn main():\n\tprint({expr})\n")
    }

    fn unary_mediated(links: usize) -> String {
        let mut expr = String::new();
        for _ in 0..links {
            expr.push_str("1+(-(");
        }
        expr.push('1');
        for _ in 0..links {
            expr.push_str("))");
        }
        Self::program(expr)
    }

    fn call_mediated(links: usize) -> String {
        let mut expr = String::new();
        for _ in 0..links {
            expr.push_str("1+id(");
        }
        expr.push('1');
        for _ in 0..links {
            expr.push(')');
        }
        Self::program(expr)
    }

    fn nested_calls(links: usize) -> String {
        let mut expr = String::new();
        for _ in 0..links {
            expr.push_str("id(");
        }
        expr.push('1');
        for _ in 0..links {
            expr.push(')');
        }
        Self::program(expr)
    }

    fn identity_expr(expr: &str, links: usize) -> String {
        let mut wrapped = String::new();
        for _ in 0..links {
            wrapped.push_str("id(");
        }
        wrapped.push_str(expr);
        for _ in 0..links {
            wrapped.push(')');
        }
        wrapped
    }

    fn identity_calls(expr: &str, links: usize) -> String {
        Self::program(Self::identity_expr(expr, links))
    }

    fn nested_matches(depth: usize) -> String {
        let mut src = String::from("fn main():\n");
        for level in 0..=depth {
            src.push_str(&"\t".repeat(2 * level + 1));
            src.push_str("match 1:\n");
            src.push_str(&"\t".repeat(2 * level + 2));
            src.push_str("1:\n");
        }
        src.push_str(&"\t".repeat(2 * depth + 3));
        src.push_str("print(0)\n");
        for level in (0..=depth).rev() {
            src.push_str(&"\t".repeat(2 * level + 2));
            src.push_str("_:\n");
            src.push_str(&"\t".repeat(2 * level + 3));
            src.push_str("print(0)\n");
        }
        src
    }

    fn nested_catches(depth: usize) -> String {
        let mut src = String::from("error E\nfn find() -> E!int:\n\treturn E\nfn main():\n");
        for level in 0..=depth {
            src.push_str(&"\t".repeat(level + 1));
            if level == 0 {
                src.push_str("value = find() catch as err:\n");
            } else {
                src.push_str("E: find() catch as err:\n");
            }
        }
        src.push_str(&"\t".repeat(depth + 2));
        src.push_str("E: 0\n");
        src.push_str("\tprint(value)\n");
        src
    }

    fn scalar_shapes(depth: usize) -> Vec<String> {
        if depth == 0 {
            return vec!["1".to_string()];
        }
        let mut shapes = Vec::new();
        for inner in Self::scalar_shapes(depth - 1) {
            shapes.push(format!("-({inner})"));
            shapes.push(format!("({inner})+1"));
            shapes.push(format!("1+({inner})"));
            shapes.push(format!("({inner})+(1+1)"));
        }
        shapes
    }

    fn diagnostic_cases() -> Vec<(&'static str, String)> {
        vec![
            ("division_by_zero", Self::program("1/(1-1)".to_string())),
            (
                "overflow",
                Self::program("9223372036854775807+1".to_string()),
            ),
            ("never_rhs", Self::program("1+panic(\"boom\")".to_string())),
            ("never_lhs", Self::program("panic(\"boom\")+1".to_string())),
        ]
    }

    fn small_cases() -> Vec<(&'static str, String)> {
        vec![
            ("operators", Self::program("1+2*3-4".to_string())),
            (
                "invalid_operator",
                Self::program("1+true".to_string()),
            ),
            ("calls", Self::program("id(1+id(2))".to_string())),
            (
                "invalid_call",
                Self::program("missing(1+true)".to_string()),
            ),
            (
                "reserved_call_diagnostic_order",
                Self::program("range(1+true)".to_string()),
            ),
            (
                "call_arity_and_argument_diagnostic_order",
                Self::program("id(1+true, 2)".to_string()),
            ),
            (
                "expected_struct_argument",
                "struct Point:\n\tx: int\n\ty: int\nfn norm(p: Point) -> int:\n\treturn p.x\nfn main():\n\tprint(norm(Point{x=1, y=2}))\n".to_string(),
            ),
            (
                "materialization_call",
                "fn main():\n\ts = \"abc\"\n\tprint(str(s[0:1]))\n".to_string(),
            ),
            (
                "anonymous_struct",
                "fn main():\n\tp = {x=1, y=2}\n\tprint(p.x)\n".to_string(),
            ),
            (
                "invalid_enum_payload",
                "enum Shape:\n\tCircle(int)\nfn main():\n\ts = Shape.Circle(\"bad\")\n".to_string(),
            ),
            (
                "invalid_error_payload",
                "error E(int)\nfn main():\n\te = E(\"bad\")\n".to_string(),
            ),
            (
                "invalid_field",
                "struct Point:\n\tx: int\nfn main():\n\tp = Point{x=1}\n\tprint(p.y)\n".to_string(),
            ),
            (
                "methods",
                "fn main():\n\tprint(\"abc\".len())\n".to_string(),
            ),
            (
                "invalid_method",
                "fn main():\n\tprint(1.len())\n".to_string(),
            ),
            (
                "slice_and_index",
                "fn main():\n\tb = b\"abc\"\n\tprint(b[0])\n\tprint(b[0:1])\n".to_string(),
            ),
            (
                "invalid_index",
                "fn main():\n\tprint(1[1+true])\n".to_string(),
            ),
            (
                "invalid_slice",
                "fn main():\n\tprint(1[1+true:2])\n".to_string(),
            ),
            (
                "lowercase_enum_method",
                "enum color:\n\tRed\nfn main():\n\tprint(color.red(1+true))\n".to_string(),
            ),
            (
                "struct_name_method",
                "struct Point:\n\tx: int\nfn main():\n\tprint(Point.make(1+true))\n".to_string(),
            ),
            (
                "unit_variant_field",
                "enum Color:\n\tRed\nfn main():\n\tprint(Color.Red)\n".to_string(),
            ),
            (
                "positional_named_enum",
                "enum Shape:\n\tRectangle(width: int)\nfn main():\n\ts = Shape.Rectangle(1+true)\n".to_string(),
            ),
            (
                "unit_error_with_payload",
                "error E\nfn main():\n\te = E(1+true)\n".to_string(),
            ),
            (
                "borrow",
                "fn inc(inout x: int):\n\tx += 1\nfn main():\n\tmut n = 1\n\tinc(&n)\n".to_string(),
            ),
            (
                "invalid_borrow",
                "fn main():\n\tmut n = 1\n\tprint(&n)\n".to_string(),
            ),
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
            (
                "lowercase_method_borrow",
                "fn main():\n\tmut n = 1\n\tvalue = \"abc\".len(&n)\n".to_string(),
            ),
            (
                "lowercase_enum_borrow_recovery",
                "enum color:\n\tred(v: int)\nfn main():\n\tmut n = 1\n\tvalue = color.red(&n)\n".to_string(),
            ),
            (
                "struct_and_field",
                "struct Point:\n\tx: int\n\ty: int\nfn main():\n\tp = Point{x=1, y=2}\n\tprint(p.x)\n".to_string(),
            ),
            (
                "invalid_struct",
                "struct Point:\n\tx: int\nfn main():\n\tp = Point{z=1}\n".to_string(),
            ),
            (
                "enum",
                "enum Shape:\n\tCircle(int)\nfn main():\n\ts = Shape.Circle(1)\n".to_string(),
            ),
            (
                "error_construct",
                "error E(int)\nfn main():\n\te = E(1)\n".to_string(),
            ),
            (
                "match",
                "fn main():\n\tvalue = match 1:\n\t\t1: 10\n\t\t_: 20\n\tprint(value)\n".to_string(),
            ),
            (
                "statement_match_scopes",
                "enum Opt:\n\tSome(value: int)\n\tNone\nfn f(o: Opt) -> int:\n\tmatch o:\n\t\tOpt.Some(v):\n\t\t\tw = v + 1\n\t\t\treturn w\n\t\tOpt.None:\n\t\t\treturn 0\n".to_string(),
            ),
            (
                "diverging_match",
                "fn f(b: bool) -> int:\n\tmatch b:\n\t\ttrue: panic(\"a\")\n\t\tfalse: return 7\nfn main():\n\tprint(f(false))\n".to_string(),
            ),
            (
                "invalid_match_join",
                "enum Opt:\n\tSome(value: int)\n\tNone\nfn main():\n\to = Opt.Some{value=5}\n\tx = match o:\n\t\tOpt.Some(v): v\n\t\tOpt.None: \"s\"\n".to_string(),
            ),
            (
                "catch",
                "error E\nfn find() -> E!int:\n\treturn E\nfn main():\n\tvalue = find() catch as err:\n\t\tE: 0\n\tprint(value)\n".to_string(),
            ),
            (
                "try",
                "error E\nfn inner() -> E!int:\n\treturn 1\nfn outer() -> E!int:\n\tvalue = try inner()\n\treturn value\n".to_string(),
            ),
            (
                "assert_desugar",
                "fn main():\n\tassert(1+1 == 2)\n".to_string(),
            ),
        ]
    }
}

fn run_with_expr_limit(src: &str, limit: u32) -> Result<RunOk, Vec<Diag>> {
    with_expr_limit(limit, || run(src))
}

type Differential = (
    Vec<Tir>,
    Vec<Diag>,
    ryo_core::compilation::CompilationContext,
);

fn run_differential(src: &str) -> Differential {
    super::super::tests::run_with_errors_and_context(src)
}

fn run_differential_with_expr_limit(src: &str, limit: u32) -> Differential {
    with_expr_limit(limit, || run_differential(src))
}

fn snapshot((tirs, diags, context): Differential) -> String {
    let pool = context.pool();
    tirs.iter()
        .map(|tir| {
            let registered = context
                .declarations()
                .name(tir.decl)
                .expect("body declaration must resolve a registered declaration");
            assert_eq!(
                registered,
                pool.str(tir.name),
                "body compatibility name does not match its declaration"
            );
            let decl_index = tir.decl.index();
            let mut context_neutral_extra = tir.extra.clone();
            for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
                if inst.tag != TirTag::Call {
                    continue;
                }
                let call = tir.call_view(ryo_core::tir::TirRef::from_raw(index as u32));
                if let Some(callee) = call.callee {
                    let registered = context
                        .declarations()
                        .name(callee)
                        .expect("direct call must resolve a registered declaration");
                    assert_eq!(
                        registered,
                        pool.str(call.name),
                        "direct call compatibility name does not match its declaration"
                    );
                } else {
                    assert!(
                        ryo_core::builtins::is_runtime_callee(call.name, pool),
                        "declaration-free call must name a registered runtime callee"
                    );
                }
                let TirData::Extra(range) = inst.data else {
                    unreachable!("calls carry extra payloads")
                };
                context_neutral_extra[range.as_range().start] = 0;
            }
            let mut direct_catch_matches = tir
                .direct_catch_matches
                .iter()
                .map(|inst| inst.raw())
                .collect::<Vec<_>>();
            direct_catch_matches.sort_unstable();
            format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                tir.name,
                decl_index,
                tir.params,
                tir.return_type,
                tir.instructions,
                context_neutral_extra,
                tir.body,
                tir.spans,
                tir.span,
                tir.contains_match,
                direct_catch_matches
            )
        })
        .chain(std::iter::once(format!("{diags:?}")))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
#[should_panic(expected = "body declaration must resolve a registered declaration")]
fn snapshot_rejects_unregistered_body_declaration() {
    let mut differential =
        run_differential("fn id() -> int:\n\treturn 1\nfn main():\n\tprint(id())\n");
    differential.0[0].decl = DeclId::NONE;
    snapshot(differential);
}

#[test]
#[should_panic(expected = "direct call must resolve a registered declaration")]
fn snapshot_rejects_unregistered_direct_call() {
    let mut differential =
        run_differential("fn id() -> int:\n\treturn 1\nfn main():\n\tprint(id())\n");
    let mut changed = false;
    for tir in &mut differential.0 {
        for index in 1..tir.instructions.len() {
            if tir.instructions[index].tag != TirTag::Call {
                continue;
            }
            let TirData::Extra(range) = tir.instructions[index].data else {
                unreachable!("calls carry extra payloads")
            };
            let has_user_callee = tir
                .call_view(ryo_core::tir::TirRef::from_raw(index as u32))
                .callee
                .is_some();
            if has_user_callee {
                let start = range.as_range().start;
                tir.extra[start] = 0;
                tir.extra[start + 1] = u32::MAX;
                changed = true;
            }
        }
    }
    assert!(changed, "fixture must contain a direct call");
    snapshot(differential);
}

#[test]
#[should_panic(expected = "declaration-free call must name a registered runtime callee")]
fn snapshot_rejects_declaration_free_user_call() {
    let mut differential =
        run_differential("fn id() -> int:\n\treturn 1\nfn main():\n\tprint(id())\n");
    let mut changed = false;
    for tir in &mut differential.0 {
        for index in 1..tir.instructions.len() {
            if tir.instructions[index].tag != TirTag::Call {
                continue;
            }
            let TirData::Extra(range) = tir.instructions[index].data else {
                unreachable!("calls carry extra payloads")
            };
            let call = tir.call_view(ryo_core::tir::TirRef::from_raw(index as u32));
            if call.callee.is_some() {
                let mut replacement = Vec::new();
                let replacement_range = ryo_core::tir::call_extra::encode_builtin(
                    &mut replacement,
                    call.name,
                    &[],
                    &[],
                );
                assert_eq!(
                    range.len, replacement_range.len,
                    "fixture must contain a zero-argument call"
                );
                tir.extra[range.as_range()]
                    .copy_from_slice(&replacement[replacement_range.as_range()]);
                changed = true;
            }
        }
    }
    assert!(changed, "fixture must contain a direct call");
    snapshot(differential);
}

fn run_deep_repro(test_name: &str, src: String) {
    if std::env::var_os(DEEP_REPRO_CHILD).is_some() {
        run(&src).expect("deep expression should analyze");
        return;
    }
    let output = Command::new(std::env::current_exe().expect("current test executable"))
        .args([test_name, "--exact", "--nocapture"])
        .env(DEEP_REPRO_CHILD, "1")
        .output()
        .expect("spawn deep expression child");
    assert!(
        output.status.success(),
        "deep expression child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn unary_mediated_rhs_chain_analyzes_without_overflow() {
    run_deep_repro(
        "sema::expr::walker_tests::unary_mediated_rhs_chain_analyzes_without_overflow",
        DeepExpr::unary_mediated(126),
    );
}

#[test]
fn call_mediated_rhs_chain_analyzes_without_overflow() {
    run_deep_repro(
        "sema::expr::walker_tests::call_mediated_rhs_chain_analyzes_without_overflow",
        DeepExpr::call_mediated(127),
    );
}

#[test]
fn nested_call_chain_analyzes_without_overflow() {
    run_deep_repro(
        "sema::expr::walker_tests::nested_call_chain_analyzes_without_overflow",
        DeepExpr::nested_calls(254),
    );
}

#[test]
fn over_depth_expression_recovers_with_error_typed_unreachable() {
    let (tirs, diags, context) = run_with_errors(&DeepExpr::nested_calls(255));
    let pool = context.pool();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, DiagCode::NestingLimitExceeded);

    let main = tir_named(&tirs, pool, "main");
    let recovery = main.instructions[1..]
        .iter()
        .find(|inst| matches!(inst.tag, TirTag::Unreachable))
        .expect("over-depth expression should recover with Unreachable");
    assert_eq!(recovery.ty, pool.error_type());
}

#[test]
fn nested_match_expressions_analyze_without_overflow() {
    run_deep_repro(
        "sema::expr::walker_tests::nested_match_expressions_analyze_without_overflow",
        DeepExpr::nested_matches(100),
    );
}

#[test]
fn nested_catch_expressions_analyze_without_overflow() {
    run_deep_repro(
        "sema::expr::walker_tests::nested_catch_expressions_analyze_without_overflow",
        DeepExpr::nested_catches(100),
    );
}

#[test]
fn scalar_trees_match_at_every_depth_limit() {
    for depth in 0..=4 {
        for expr in DeepExpr::scalar_shapes(depth) {
            let src = DeepExpr::program(expr.clone());
            let baseline = snapshot(run_differential(&src));
            for limit in [0, 1, 64] {
                assert_eq!(
                    snapshot(run_differential_with_expr_limit(&src, limit)),
                    baseline,
                    "{expr} differed at expression depth limit {limit}"
                );
            }
        }
    }
}

#[test]
fn scalar_diagnostics_match_at_every_depth_limit() {
    for (name, src) in DeepExpr::diagnostic_cases() {
        let baseline = snapshot(run_differential(&src));
        for limit in [0, 1, 64] {
            assert_eq!(
                snapshot(run_differential_with_expr_limit(&src, limit)),
                baseline,
                "{name} differed at expression depth limit {limit}"
            );
        }
    }
}

fn run_recovering_with_expr_limit(src: &str, limit: u32) -> Differential {
    with_expr_limit(limit, || {
        let mut pool = InternPool::new();
        let (ast, parse_diags) =
            crate::parse::parse_source(src, &mut pool).expect("parser recovery");
        let mut sink = DiagSink::new();
        for diag in parse_diags {
            sink.emit(diag);
        }
        let uir = crate::astgen::generate(&ast, &mut pool, &mut sink);
        let mut context = ryo_core::compilation::CompilationContext::with_pool(pool);
        let tirs = super::super::analyze(&uir, &mut sink, src, Path::new("<test>"), &mut context);
        (tirs, sink.into_diags(), context)
    })
}

#[test]
fn lowercase_named_method_diagnostics_match_at_every_depth_limit() {
    let src = "fn main():\n\tvalue = obj.method(arg=1)\n";
    let baseline = snapshot(run_recovering_with_expr_limit(src, 64));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_recovering_with_expr_limit(src, limit)),
            baseline,
            "lowercase named-method recovery differed at limit {limit}"
        );
    }
}

#[test]
fn small_expression_families_match_at_every_depth_limit() {
    for (name, src) in DeepExpr::small_cases() {
        let baseline = snapshot(run_differential(&src));
        for limit in [0, 1, 64] {
            assert_eq!(
                snapshot(run_differential_with_expr_limit(&src, limit)),
                baseline,
                "{name} differed at expression depth limit {limit}"
            );
        }
    }
}
#[test]
fn resolution_broken_nested_match_arm_matches_at_every_depth_limit() {
    let unary = format!("{}0{}", "-(".repeat(70), ")".repeat(70));
    let src = format!(
        "fn id(x: int) -> int:\n\treturn x\n\nfn main():\n\tmatch 0:\n\t\t0:\n\t\t\tvalue = match 1:\n\t\t\t\ttrue: {unary}\n\t\t\t\t_: 0\n\t\t\tprint(value)\n\t\t_:\n\t\t\tprint(0)\n",
    );
    let baseline = snapshot(run_differential(&src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(&src, limit)),
            baseline
        );
    }
}

#[test]
fn unknown_struct_suppresses_field_diagnostics_at_every_depth_limit() {
    let src = DeepExpr::identity_calls("1+(Missing{x=missing()})", 70);
    for limit in [0, 1, 64] {
        let diags = run_with_expr_limit(&src, limit).expect_err("struct must be unknown");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, ryo_core::diag::DiagCode::UnknownType);
    }
}

#[test]
fn undefined_function_diagnostic_follows_argument_diagnostics() {
    let src = DeepExpr::identity_calls("missing(1+true)", 70);
    for limit in [0, 1, 64] {
        let diags = run_with_expr_limit(&src, limit).expect_err("call must be invalid");
        assert_eq!(diags.len(), 2, "{diags:?}");
        assert_eq!(diags[0].code, ryo_core::diag::DiagCode::TypeMismatch);
        assert_eq!(diags[1].code, ryo_core::diag::DiagCode::UndefinedFunction);
    }
}

#[test]
fn direct_catch_marker_is_preserved_at_every_depth_limit() {
    let src = r#"error A(str)
fn id(move x: str) -> str:
	return x
fn describe(err: A, move message: str) -> str:
	return err.message()
fn find() -> A!str:
	return A("message")
fn main():
	value = find() catch as err:
		A(message): describe(err, message)
	print(value)
"#;
    let src = src.replace(
        "A(message): describe(err, message)",
        &format!(
            "A(message): {}describe(err, message){}",
            "id(".repeat(70),
            ")".repeat(70)
        ),
    );
    for limit in [0, 1, 64] {
        let (tirs, context) = run_with_expr_limit(&src, limit).expect("direct catch analyzes");
        let pool = context.pool();
        let main = tirs
            .iter()
            .find(|tir| pool.str(tir.name) == "main")
            .expect("main TIR");
        assert_eq!(main.direct_catch_matches.len(), 1, "limit {limit}");
    }
}

fn expected_type_struct_chain(depth: usize) -> String {
    let mut src = String::from("struct S0:\n\tvalue: int\n");
    for index in 1..=depth {
        src.push_str(&format!("struct S{index}:\n\tvalue: S{}\n", index - 1));
    }
    src.push_str(&format!(
        "fn make() -> S{depth}:\n\treturn S{depth}{{value="
    ));
    for index in (0..depth).rev() {
        src.push_str(&format!("S{index}{{value="));
    }
    src.push('0');
    for _ in 0..=depth {
        src.push('}');
    }
    src.push_str("\nfn main():\n\tvalue = make()\n");
    src
}

#[test]
fn expected_type_struct_chain_analyzes_without_overflow() {
    run_deep_repro(
        "sema::expr::walker_tests::expected_type_struct_chain_analyzes_without_overflow",
        expected_type_struct_chain(250),
    );
}

#[test]
fn composite_diagnostics_match_at_every_depth_limit() {
    let cases = [
        (
            "error_slice_base",
            DeepExpr::program("missing[1+true:2]".to_string()),
        ),
        (
            "borrow_before_inner",
            DeepExpr::program("print(&missing)".to_string()),
        ),
        (
            "unknown_error_member",
            "errors IoError:\n\tEof\nfn main():\n\tvalue = IoError.Unknown(missing())\n"
                .to_string(),
        ),
        (
            "struct_field_order",
            "struct Point:\n\tx: int\nfn main():\n\tp = Point{z=1+true, x=missing()}\n".to_string(),
        ),
        (
            "duplicate_enum_field_order",
            "enum Shape:\n\tRectangle(width: int)\nfn main():\n\tshape = Shape.Rectangle{width=1+true, width=missing()}\n"
                .to_string(),
        ),
        (
            "error_payload_order",
            "error E(int, int)\nfn main():\n\tvalue = E(1+true, missing())\n".to_string(),
        ),
        (
            "never_under_unary",
            DeepExpr::program("-panic(\"boom\")".to_string()),
        ),
        (
            "never_under_composite",
            DeepExpr::program("({x=panic(\"boom\")}).x".to_string()),
        ),
    ];
    for (name, src) in cases {
        let baseline = snapshot(run_differential(&src));
        for limit in [0, 1, 64] {
            assert_eq!(
                snapshot(run_differential_with_expr_limit(&src, limit)),
                baseline,
                "{name} differed at expression depth limit {limit}"
            );
        }
    }
}

#[test]
fn never_rejection_matches_at_every_depth_limit() {
    for src in [
        DeepExpr::program("-panic(\"boom\")".to_string()),
        DeepExpr::program("({x=panic(\"boom\")}).x".to_string()),
    ] {
        let baseline = snapshot(run_differential(&src));
        for limit in [0, 1, 64] {
            assert_eq!(
                snapshot(run_differential_with_expr_limit(&src, limit)),
                baseline
            );
        }
    }
}

#[test]
fn nested_expected_struct_coercions_match_at_every_depth_limit() {
    let src = r#"error A
error B
struct AnonymousNested:
	value: {value: (A | B)!int}
struct NamedNested:
	value: {value: (A | B)!int}
fn main():
	anonymous = AnonymousNested{value={value=1}}
	named = NamedNested{value={value=A}}
"#;
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline
        );
    }
}

#[test]
fn view_field_diagnostics_match_at_every_depth_limit() {
    let src = r#"error E
fn take(value: {value: E!int}):
	return
fn main():
	text = "fixture"
	take({value=text[:]})
"#;
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline,
            "view-field diagnostics differed at expression depth limit {limit}"
        );
    }
}

#[test]
fn shallow_analysis_does_not_start_allocating_machine() {
    let src = DeepExpr::program("1+2*3-4".to_string());
    super::walker::reset_machine_call_count();
    run(&src).expect("shallow expression analyzes");
    assert_eq!(super::walker::machine_call_count(), 0);
    run_with_expr_limit(&src, 0).expect("forced fallback analyzes");
    assert!(super::walker::machine_call_count() > 0);
}

#[test]
fn shallow_statements_do_not_start_allocating_machine() {
    let src = "fn condition() -> bool:\n\treturn true\nfn limit() -> int:\n\treturn 1\nfn main():\n\tif condition():\n\t\twhile condition():\n\t\t\tfor i in range(0, limit()):\n\t\t\t\tprint(i)\n";
    super::walker::reset_machine_call_count();
    run(src).expect("shallow statements analyze");
    assert_eq!(super::walker::machine_call_count(), 0);
}

#[test]
fn match_return_struct_literal_uses_function_return_type() {
    let src = r#"error A
error B
fn narrow() -> A!int:
	return 3
fn choose() -> {value: (A | B)!int}:
	result = match 1:
		1:
			return {value=narrow()}
		_:
			return {value=1}
	return result
"#;
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline
        );
    }
}

#[test]
fn borrowed_match_scrutinee_matches_at_every_depth_limit() {
    let src = r#"enum Opt:
	Some(value: int)
	None
fn main():
	o = Opt.Some{value=5}
	x = match &o:
		Opt.Some(v): v
		Opt.None: 0
	print(x)
"#;
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline
        );
    }
}

#[test]
fn replay_paths_diagnose_each_borrow_once_at_every_depth_limit() {
    let deep_statement = nested_statements(NestedStatement::If, 70, false)
        .replace("fn main():\n", "fn main():\n\tmut n = 1\n")
        .replace("value = 1", "x = &n");
    let cases = [
        ("unary", "fn main():\n\tmut n = 1\n\tx = -&n\n".to_string()),
        ("deep_statement", deep_statement),
    ];
    for (name, src) in cases {
        for limit in [0, 1, 64] {
            let (_tirs, diags, _context) = run_differential_with_expr_limit(&src, limit);
            let mismatches = diags
                .iter()
                .filter(|diag| diag.code == DiagCode::BorrowMismatch)
                .collect::<Vec<_>>();
            assert_eq!(mismatches.len(), 1, "{name} at limit {limit}: {diags:?}");
        }
    }
}

#[test]
fn nested_borrow_scrutinee_diagnoses_once_at_every_depth_limit() {
    for limit in [0, 1, 64] {
        let mut pool = InternPool::new();
        let name = pool.intern_str("n");
        let mut builder = UirBuilder::new();
        let read = builder.var_ref(name, Span::EMPTY);
        let inner = builder.borrow(read, Span::EMPTY);
        let outer = builder.borrow(inner, Span::EMPTY);
        let body = builder.int_literal(0, Span::EMPTY);
        let root = builder.match_expr(
            outer,
            &[ryo_core::uir::UirMatchArm {
                span: Span::EMPTY,
                pattern: ryo_core::uir::UirPattern::Wildcard,
                body: ryo_core::uir::UirArmBody::Expr(body),
            }],
            Span::EMPTY,
        );
        let uir = finish_body(builder, &mut pool, root);
        let map = uir.compute_body_map().unwrap();
        let mut fcx = test_func_ctx(&uir, &map, &mut pool);
        let mut scope = Scope::new(fcx.next_scope());
        let int_ty = pool.int();
        scope.insert_binding(&mut fcx, name, int_ty, true, false, Span::EMPTY);
        let mut sink = DiagSink::new();
        let mut context = ryo_core::compilation::CompilationContext::new();
        let mut sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            Path::new("<test>"),
            &mut context,
        );

        with_expr_limit(limit, || {
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                root,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
        });

        drop(sema);
        let diags = sink.into_diags();
        let mismatches = diags
            .iter()
            .filter(|diag| diag.code == DiagCode::BorrowMismatch)
            .collect::<Vec<_>>();
        assert_eq!(mismatches.len(), 1, "limit {limit}: {diags:?}");
    }
}

#[test]
fn error_slice_base_still_validates_cached_borrow_bound_at_every_depth_limit() {
    for limit in [0, 1, 64] {
        let mut pool = InternPool::new();
        let missing = pool.intern_str("missing");
        let name = pool.intern_str("n");
        let mut builder = UirBuilder::new();
        let base = builder.var_ref(missing, Span::EMPTY);
        let read = builder.var_ref(name, Span::EMPTY);
        let bound = builder.borrow(read, Span::EMPTY);
        let root = builder.slice(base, Some(bound), None, Span::EMPTY);
        let uir = finish_body(builder, &mut pool, root);
        let map = uir.compute_body_map().unwrap();
        let mut fcx = test_func_ctx(&uir, &map, &mut pool);
        let mut scope = Scope::new(fcx.next_scope());
        let int_ty = pool.int();
        scope.insert_binding(&mut fcx, name, int_ty, true, false, Span::EMPTY);
        let mut sink = DiagSink::new();
        let mut context = ryo_core::compilation::CompilationContext::new();
        let mut sema = SemaPreparation::new(
            &uir,
            &mut pool,
            &mut sink,
            "",
            Path::new("<test>"),
            &mut context,
        );

        with_expr_limit(limit, || {
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                bound,
                NeverMode::Reject,
                SemaExprContext::root().call_arg(),
            );
            assert!(fcx.get(bound).is_some(), "limit {limit}");
            assert_eq!(sema.sink.error_count(), 0, "limit {limit}");
            analyze_expr_with(
                &mut sema,
                &mut fcx,
                &scope,
                root,
                NeverMode::Reject,
                SemaExprContext::root(),
            );
        });

        drop(sema);
        let diags = sink.into_diags();
        let codes = diags.iter().map(|diag| diag.code).collect::<Vec<_>>();
        assert_eq!(
            codes,
            vec![DiagCode::UndefinedVariable, DiagCode::BorrowMismatch],
            "limit {limit}: {diags:?}"
        );
    }
}

#[test]
fn named_struct_uses_declared_shape_not_incompatible_call_target() {
    let src = r#"struct Point:
	x: int
struct Other:
	y: int
fn take(other: Other):
	return
fn main():
	take(Point{x=1})
"#;
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline
        );
    }
}

#[test]
fn non_struct_call_target_does_not_reach_struct_layout_lookup() {
    for literal in ["Point{x=1}", "{x=1}"] {
        let src = format!(
            "struct Point:\n\tx: int\nfn take(value: int):\n\treturn\nfn main():\n\ttake({literal})\n"
        );
        let baseline = snapshot(run_differential(&src));
        for limit in [0, 1, 64] {
            assert_eq!(
                snapshot(run_differential_with_expr_limit(&src, limit)),
                baseline
            );
        }
    }
}

#[test]
fn compound_field_struct_literal_matches_at_every_depth_limit() {
    let src = r#"error A
struct Holder:
	inner: {value: A!int}
fn main():
	mut holder = Holder{inner={value=1}}
	match 1:
		1:
			holder.inner += {value=true}
		_:
			print(0)
"#;
    let baseline_diags = run(src).expect_err("compound struct assignment must be invalid");
    assert_eq!(baseline_diags.len(), 1, "{baseline_diags:?}");
    assert_eq!(
        baseline_diags[0].code,
        ryo_core::diag::DiagCode::UnsupportedOperator
    );
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline,
            "compound-field RHS gained an expected struct target at limit {limit}"
        );
    }
}

#[test]
fn non_simple_match_arm_statements_use_one_machine() {
    let cases = [
        (
            "if_elif_else",
            "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\tif true:\n\t\t\t\tprint(1)\n\t\t\telif false:\n\t\t\t\tprint(2)\n\t\t\telse:\n\t\t\t\tprint(3)\n\t\t_:\n\t\t\tprint(0)\n",
        ),
        (
            "while",
            "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\twhile false:\n\t\t\t\tprint(1)\n\t\t_:\n\t\t\tprint(0)\n",
        ),
        (
            "for_range",
            "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\tfor i in range(0, 3):\n\t\t\t\tprint(i)\n\t\t_:\n\t\t\tprint(0)\n",
        ),
        (
            "declaration_and_assignment",
            "fn main():\n\tmut value = 0\n\tmatch 1:\n\t\t1:\n\t\t\tother = 1\n\t\t\tvalue = other\n\t\t_:\n\t\t\tprint(0)\n",
        ),
        (
            "return",
            "fn choose() -> int:\n\tmatch 1:\n\t\t1:\n\t\t\treturn 1\n\t\t_:\n\t\t\treturn 0\n",
        ),
        (
            "anonymous_struct_return_error_union",
            r#"error A
error B
fn narrow() -> A!int:
	return 3
fn choose() -> {value: (A | B)!int}:
	match 1:
		1:
			return {value=narrow()}
		_:
			return {value=1}
"#,
        ),
    ];
    for (name, src) in cases {
        run(src).unwrap_or_else(|diags| panic!("{name} baseline failed: {diags:?}"));
        let baseline = snapshot(run_differential(src));
        super::walker::reset_machine_call_count();
        let analyzed = snapshot(run_differential_with_expr_limit(src, 0));
        assert_eq!(
            super::walker::machine_call_count(),
            1,
            "{name} started nested sema machines"
        );
        assert_eq!(analyzed, baseline, "{name} changed forced-limit analysis");
    }
}

#[test]
fn non_simple_match_arm_statement_diagnostics_match_at_every_depth_limit() {
    let cases = [
        (
            "if_elif_else",
            "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\tif true:\n\t\t\t\tprint(1)\n\t\t\telif false:\n\t\t\t\tprint(2)\n\t\t\telse:\n\t\t\t\tprint(3)\n\t\t_: 0\n",
        ),
        (
            "while",
            "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\twhile false:\n\t\t\t\tprint(1)\n\t\t_: 0\n",
        ),
        (
            "for_range",
            "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\tfor i in range(0, 3):\n\t\t\t\tprint(i)\n\t\t_: 0\n",
        ),
        (
            "declaration_and_assignment",
            "fn main():\n\tmut value = 0\n\tmatch 1:\n\t\t1:\n\t\t\tother = 1\n\t\t\tvalue = other\n\t\t_: 0\n",
        ),
    ];
    for (name, src) in cases {
        let baseline_diags = run(src).expect_err("falling statement arm must be invalid");
        assert!(
            baseline_diags
                .iter()
                .any(|diag| diag.code == ryo_core::diag::DiagCode::ArmNoValue),
            "{name} baseline did not report E0135: {baseline_diags:?}"
        );
        let baseline = snapshot(run_differential(src));
        for limit in [0, 1, 64] {
            assert_eq!(
                snapshot(run_differential_with_expr_limit(src, limit)),
                baseline,
                "{name} changed diagnostics at limit {limit}"
            );
        }
    }
}

#[test]
fn statement_arm_dead_store_warnings_match_at_every_depth_limit() {
    let src = "fn main():\n\tmatch 1:\n\t\t1:\n\t\t\tfor i in range(0, 1):\n\t\t\t\tprint(0)\n\t\t_:\n\t\t\tprint(0)\n";
    let (tirs, diags, context) = run_differential(src);
    assert!(!tirs.is_empty(), "warning analysis must retain TIR");
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].severity, ryo_core::diag::Severity::Warning);
    assert_eq!(diags[0].code, ryo_core::diag::DiagCode::DeadStore);
    let baseline = snapshot((tirs, diags, context));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline,
            "statement-arm warning differed at limit {limit}"
        );
    }
}

#[derive(Clone, Copy)]
enum NestedStatement {
    If,
    While,
    For,
}

fn nested_statements(kind: NestedStatement, depth: usize, non_literal: bool) -> String {
    let helper = match (kind, non_literal) {
        (NestedStatement::For, true) => "fn limit() -> int:\n\treturn 1\n",
        (_, true) => "fn condition() -> bool:\n\treturn true\n",
        (_, false) => "",
    };
    let mut src = format!("{helper}fn main():\n");
    for level in 0..depth {
        src.push_str(&"\t".repeat(level + 1));
        match (kind, non_literal) {
            (NestedStatement::If, false) => src.push_str("if true:\n"),
            (NestedStatement::If, true) => src.push_str("if condition():\n"),
            (NestedStatement::While, false) => src.push_str("while true:\n"),
            (NestedStatement::While, true) => src.push_str("while condition():\n"),
            (NestedStatement::For, false) => src.push_str("for i in range(0, 1):\n"),
            (NestedStatement::For, true) => src.push_str("for i in range(0, limit()):\n"),
        }
    }
    src.push_str(&"\t".repeat(depth + 1));
    src.push_str("value = 1\n");
    src
}

fn run_deep_statement_repro(test_name: &str, src: String) {
    if std::env::var_os(DEEP_REPRO_CHILD).is_some() {
        super::walker::reset_machine_call_count();
        run(&src).expect("deep statements should analyze");
        assert_eq!(
            super::walker::machine_call_count(),
            1,
            "deep statements must share one active sema machine"
        );
        return;
    }
    let output = Command::new(std::env::current_exe().expect("current test executable"))
        .args([test_name, "--exact", "--nocapture"])
        .env(DEEP_REPRO_CHILD, "1")
        .output()
        .expect("spawn deep statement child");
    assert!(
        output.status.success(),
        "deep statement child failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn nested_literal_ifs_use_one_machine_at_default_limit() {
    run_deep_statement_repro(
        "sema::expr::walker_tests::nested_literal_ifs_use_one_machine_at_default_limit",
        nested_statements(NestedStatement::If, 128, false),
    );
}

#[test]
fn nested_call_ifs_use_one_machine_at_default_limit() {
    run_deep_statement_repro(
        "sema::expr::walker_tests::nested_call_ifs_use_one_machine_at_default_limit",
        nested_statements(NestedStatement::If, 128, true),
    );
}

#[test]
fn nested_literal_whiles_use_one_machine_at_default_limit() {
    run_deep_statement_repro(
        "sema::expr::walker_tests::nested_literal_whiles_use_one_machine_at_default_limit",
        nested_statements(NestedStatement::While, 128, false),
    );
}

#[test]
fn nested_call_whiles_use_one_machine_at_default_limit() {
    run_deep_statement_repro(
        "sema::expr::walker_tests::nested_call_whiles_use_one_machine_at_default_limit",
        nested_statements(NestedStatement::While, 128, true),
    );
}

#[test]
fn nested_literal_fors_use_one_machine_at_default_limit() {
    run_deep_statement_repro(
        "sema::expr::walker_tests::nested_literal_fors_use_one_machine_at_default_limit",
        nested_statements(NestedStatement::For, 128, false),
    );
}

#[test]
fn nested_call_fors_use_one_machine_at_default_limit() {
    run_deep_statement_repro(
        "sema::expr::walker_tests::nested_call_fors_use_one_machine_at_default_limit",
        nested_statements(NestedStatement::For, 128, true),
    );
}

#[test]
fn uppercase_call_uses_expected_struct_argument_at_every_depth_limit() {
    let src = r#"error A
fn Make(value: {value: A!int}) -> int:
	return 0
fn main():
	print(Make({value=1}))
"#;
    let (_tirs, diags, _context) = run_differential(src);
    assert!(diags.is_empty(), "{diags:?}");
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline,
            "uppercase call lost its expected struct argument at limit {limit}"
        );
    }
}

#[test]
fn uppercase_method_receiver_precedes_arguments_at_every_depth_limit() {
    let src = "fn main():\n\tprint(Missing.Method(also_missing))\n";
    let (_tirs, diags, _context) = run_differential(src);
    assert_eq!(diags.len(), 2, "{diags:?}");
    assert!(diags[0].message.contains("undefined variable: 'Missing'"));
    assert!(
        diags[1]
            .message
            .contains("undefined variable: 'also_missing'")
    );
    let baseline = snapshot(run_differential(src));
    for limit in [0, 1, 64] {
        assert_eq!(
            snapshot(run_differential_with_expr_limit(src, limit)),
            baseline,
            "receiver and argument order differed at limit {limit}"
        );
    }
}

#[test]
fn variant_state_pool_reuses_body_storage_across_walks() {
    let (uir, mut pool, root, _shared) = shared_binop_dag(InstTag::Add, 1, 2);
    let map = uir.compute_body_map().unwrap();
    let mut fcx = test_func_ctx(&uir, &map, &mut pool);
    let scope = Scope::new(fcx.next_scope());
    let mut sink = DiagSink::new();
    let mut context = ryo_core::compilation::CompilationContext::new();
    let mut sema = SemaPreparation::new(
        &uir,
        &mut pool,
        &mut sink,
        "",
        Path::new("<test>"),
        &mut context,
    );

    with_expr_limit(0, || {
        analyze_expr_with(
            &mut sema,
            &mut fcx,
            &scope,
            root,
            NeverMode::Reject,
            SemaExprContext::root(),
        );
        assert_eq!(fcx.variant_states.len(), 1);
        let capacities = fcx.variant_states[0].storage_capacities();

        analyze_expr_with(
            &mut sema,
            &mut fcx,
            &scope,
            root,
            NeverMode::Reject,
            SemaExprContext::root(),
        );
        assert_eq!(fcx.variant_states.len(), 1);
        assert_eq!(fcx.variant_states[0].storage_capacities(), capacities);
    });
}
