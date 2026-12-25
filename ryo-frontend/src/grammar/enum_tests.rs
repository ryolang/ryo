//! Enum parser tests (M11): `enum Name:` declarations with unit, tuple,
//! and named payloads; `EnumName.Variant(...)` / `EnumName.Variant{...}`
//! construction; the unit-variant field-access disambiguation; and the
//! attribute-placement widening (I-193 slice) with the `#[repr(C)]`
//! rejection. Split out of `grammar/tests.rs` per the R2 ruling —
//! grammar.rs has no headroom for inline tests; the shared parse
//! helpers live there as `pub(super)`.

use super::tests::*;
use super::*;
use chumsky::error::RichReason;

/// The `EnumDef` of a statement, panicking on any other kind.
fn enum_def(ast: &Ast, stmt: StmtId) -> &EnumDef {
    match &ast.stmt(stmt).kind {
        StmtKind::EnumDef(def) => def,
        other => panic!("expected EnumDef, got {other:?}"),
    }
}

/// The `ExprId` of an `ExprStmt`, panicking on any other kind.
fn expr_stmt(ast: &Ast, stmt: StmtId) -> ExprId {
    match &ast.stmt(stmt).kind {
        StmtKind::ExprStmt(e) => *e,
        other => panic!("expected ExprStmt, got {other:?}"),
    }
}

/// The `VariantConstruct` of an expression, panicking on any other kind.
fn variant_construct(ast: &Ast, expr: ExprId) -> &VariantConstruct {
    match &ast.expr(expr).kind {
        ExprKind::VariantConstruct(c) => c,
        other => panic!("expected VariantConstruct, got {other:?}"),
    }
}

/// The `FieldAccess` fields of an expression, panicking on any other kind.
fn field_access(ast: &Ast, expr: ExprId) -> (ExprId, Ident) {
    match ast.expr(expr).kind {
        ExprKind::FieldAccess { object, field } => (object, field),
        other => panic!("expected FieldAccess, got {other:?}"),
    }
}

fn public_diags(input: &str) -> (Ast, Vec<ryo_core::diag::Diag>) {
    let mut pool = InternPool::new();
    crate::parse::parse_source(input, &mut pool).expect("parser recovery")
}

fn postfix_error(found: &str, in_function: bool) -> String {
    let terminator = if in_function {
        "'<dedent>'"
    } else {
        "end of input"
    };
    format!(
        "found '{found}' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', something else, or {terminator}"
    )
}

/// The name of a plain `TypeExprKind::Name`, panicking otherwise.
fn type_name(texpr: &TypeExpr) -> StringId {
    match texpr.kind {
        TypeExprKind::Name {
            name,
            is_view: false,
        } => name,
        other => panic!("expected plain Name type expression, got {other:?}"),
    }
}

#[test]
fn enum_unit_variants_parse() {
    let (ast, pool) = lex_and_parse("enum Color:\n\tRed\n\tGreen\n").unwrap();
    let def = enum_def(&ast, only_stmt(&ast));
    assert_eq!(pool.str(def.name.name), "Color");
    assert!(!def.attrs.derive_eq);
    let variants = ast.enum_variants(def.variants);
    assert_eq!(variants.len(), 2);
    for (v, want) in variants.iter().zip(["Red", "Green"]) {
        assert_eq!(pool.str(v.name.name), want);
        assert_eq!(v.payload.kind, VariantKind::Unit);
        assert!(ast.struct_field_decls(v.payload.fields).is_empty());
    }
}

#[test]
fn enum_tuple_and_named_payloads_parse() {
    // Brace Law (D11): payload fields are declared with PARENS —
    // `Rectangle(width: float, ...)`; braces are construction-only.
    let (ast, pool) =
        lex_and_parse("enum Shape:\n\tCircle(float)\n\tRectangle(width: float, height: float)\n")
            .unwrap();
    let def = enum_def(&ast, only_stmt(&ast));
    let variants = ast.enum_variants(def.variants);
    assert_eq!(variants.len(), 2);

    let circle = &variants[0];
    assert_eq!(pool.str(circle.name.name), "Circle");
    assert_eq!(circle.payload.kind, VariantKind::Tuple);
    let circle_fields = ast.struct_field_decls(circle.payload.fields);
    assert_eq!(circle_fields.len(), 1);
    // Tuple payloads store bare types under synthesized "0", "1", …
    // names (the M10 tuple-sugar convention).
    assert_eq!(pool.str(circle_fields[0].0), "0");
    assert_eq!(pool.str(type_name(&circle_fields[0].1)), "float");

    let rect = &variants[1];
    assert_eq!(pool.str(rect.name.name), "Rectangle");
    assert_eq!(rect.payload.kind, VariantKind::Named);
    let rect_fields = ast.struct_field_decls(rect.payload.fields);
    assert_eq!(rect_fields.len(), 2);
    assert_eq!(pool.str(rect_fields[0].0), "width");
    assert_eq!(pool.str(type_name(&rect_fields[0].1)), "float");
    assert_eq!(pool.str(rect_fields[1].0), "height");
    assert_eq!(pool.str(type_name(&rect_fields[1].1)), "float");
}

#[test]
fn enum_tuple_payload_multi_field_synthesizes_indices() {
    let (ast, pool) = lex_and_parse("enum Pair:\n\tBoth(int, str)\n").unwrap();
    let def = enum_def(&ast, only_stmt(&ast));
    let variants = ast.enum_variants(def.variants);
    let fields = ast.struct_field_decls(variants[0].payload.fields);
    assert_eq!(variants[0].payload.kind, VariantKind::Tuple);
    assert_eq!(fields.len(), 2);
    assert_eq!(pool.str(fields[0].0), "0");
    assert_eq!(pool.str(type_name(&fields[0].1)), "int");
    assert_eq!(pool.str(fields[1].0), "1");
    assert_eq!(pool.str(type_name(&fields[1].1)), "str");
}

#[test]
fn variant_construct_positional_parses() {
    let (ast, pool) = lex_and_parse("Shape.Circle(5.0)\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(c.enum_name.name), "Shape");
    assert_eq!(pool.str(c.variant.name), "Circle");
    let args = c.args.expect("construct carries args");
    let positional = args.positional.expect("paren form is positional");
    assert!(args.named.is_none());
    let args = ast.expr_list(positional);
    assert_eq!(args.len(), 1);
    assert!(matches!(
        ast.expr(args[0]).kind,
        ExprKind::Literal(Literal::Float(v)) if v == 5.0
    ));
}

#[test]
fn variant_construct_named_parses() {
    let (ast, pool) = lex_and_parse("Shape.Rectangle{width=1.0}\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(c.enum_name.name), "Shape");
    assert_eq!(pool.str(c.variant.name), "Rectangle");
    let args = c.args.expect("construct carries args");
    let named = args.named.expect("brace form is named");
    assert!(args.positional.is_none());
    let inits = ast.struct_field_inits(named);
    assert_eq!(inits.len(), 1);
    assert_eq!(pool.str(inits[0].0), "width");
    assert!(matches!(
        ast.expr(inits[0].1).kind,
        ExprKind::Literal(Literal::Float(v)) if v == 1.0
    ));
}

#[test]
fn variant_construct_empty_positional_parses() {
    // `Name.Variant()` is a positional construct with an empty list;
    // arity is sema's job.
    let (ast, _) = lex_and_parse("Shape.Circle()\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    let args = c.args.expect("construct carries args");
    assert!(
        ast.expr_list(args.positional.expect("paren form"))
            .is_empty()
    );
    assert!(args.named.is_none());
}

#[test]
fn unit_variant_reference_stays_field_access() {
    // Disambiguation contract: bare `Ident.Ident` is an ordinary field
    // access; unit-variant meaning is sema's job (M11).
    let (ast, pool) = lex_and_parse("Color.Red\n").unwrap();
    let e = expr_stmt(&ast, only_stmt(&ast));
    let (object, field) = field_access(&ast, e);
    assert!(matches!(ast.expr(object).kind, ExprKind::Ident(_)));
    assert_eq!(pool.str(field.name), "Red");
}

#[test]
fn field_access_and_method_call_unaffected() {
    // `obj.field` keeps its field-access meaning …
    let (ast, pool) = lex_and_parse("obj.field\n").unwrap();
    let e = expr_stmt(&ast, only_stmt(&ast));
    let (_, field) = field_access(&ast, e);
    assert_eq!(pool.str(field.name), "field");

    let (ast, pool) = lex_and_parse("obj.field()\n").unwrap();
    let e = expr_stmt(&ast, only_stmt(&ast));
    let candidate = variant_construct(&ast, e);
    assert_eq!(pool.str(candidate.enum_name.name), "obj");
    assert_eq!(pool.str(candidate.variant.name), "field");
    assert_eq!(candidate.recovery, CandidateRecovery::MethodCall);
}

#[test]
fn computed_receiver_with_stale_hint_does_not_panic() {
    let (ok, _ast, errs, _pool) = lex_and_parse_recovering("get_obj().field(foo bar)\n");
    assert!(ok, "malformed input must recover");
    assert!(!errs.is_empty(), "expected a parse diagnostic");

    let (ast, _pool) = lex_and_parse("get_obj().field(foo)\n").unwrap();
    assert!(matches!(
        ast.expr(expr_stmt(&ast, only_stmt(&ast))).kind,
        ExprKind::MethodCall { .. }
    ));
}

#[test]
fn lowercase_named_method_preserves_legacy_recovery() {
    let (ok, ast, errs, pool) = lex_and_parse_recovering("obj.method(arg=1)\n");
    assert!(ok);
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    assert!(matches!(
        errs[0].reason(),
        RichReason::Custom(ParseDiag::NamedArgInParens {
            enum_name: None,
            variant: None,
        })
    ));
    let candidate = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(candidate.enum_name.name), "obj");
    assert_eq!(candidate.recovery, CandidateRecovery::MethodCall);
    let args = candidate.args.expect("method arguments");
    assert!(args.named_parens);
    assert!(args.named.is_some());
}

#[test]
fn uppercase_receiver_with_parens_is_variant_construct() {
    // The mirror of the method-call case: an uppercase-led receiver
    // followed by parens can only be variant construction.
    let (ast, pool) = lex_and_parse("Url.parse(x)\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(c.enum_name.name), "Url");
    assert_eq!(pool.str(c.variant.name), "parse");
}

#[test]
fn lowercase_brace_after_field_access_stays_an_error() {
    let src = "fn main():\n\tx = obj.field{x=1}\n";
    let (ok, ast, errs, _pool) = lex_and_parse_recovering(src);
    assert!(ok, "recovery must produce a partial program");
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    assert!(matches!(errs[0].reason(), RichReason::ExpectedFound { .. }));
    let main = fn_def(&ast, only_stmt(&ast));
    let candidate = variant_construct(&ast, assign_value(&ast, fn_body(&ast, main)[0]));
    assert_eq!(candidate.recovery, CandidateRecovery::RejectedSyntax);

    let (_, diags) = public_diags(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, ryo_core::diag::DiagCode::ParseError);
    assert_eq!(diags[0].message, postfix_error("{", true));
    assert_eq!(diags[0].span.start, src.find('{').unwrap());
    assert_eq!(diags[0].span.end, src.find('{').unwrap() + 1);
}

#[test]
fn lowercase_brace_at_top_level_uses_end_of_input_diagnostic() {
    let src = "x = obj.field{x=1}\n";
    let (_, diags) = public_diags(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].message, postfix_error("{", false));
    assert_eq!(diags[0].span.start, src.find('{').unwrap());
    assert_eq!(diags[0].span.end, src.find('{').unwrap() + 1);
}

#[test]
fn lowercase_missing_parens_preserve_legacy_error_and_recovery() {
    for (argument, found) in [("1", "1"), ("missing()", "missing")] {
        let src = format!("fn main():\n\tx = obj.field {argument}\n");
        let (ok, ast, errs, _pool) = lex_and_parse_recovering(&src);
        assert!(ok);
        assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
        let main = fn_def(&ast, only_stmt(&ast));
        let candidate = variant_construct(&ast, assign_value(&ast, fn_body(&ast, main)[0]));
        assert_eq!(candidate.recovery, CandidateRecovery::RejectedSyntax);
        let args = candidate.args.expect("recovered payload");
        assert!(args.positional.is_some());

        let (_, diags) = public_diags(&src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].message, postfix_error(found, true));
        assert_eq!(diags[0].span.start, src.find(found).unwrap());
        assert_eq!(diags[0].span.end, src.find(found).unwrap() + found.len());
    }
}

#[test]
fn function_context_resets_before_top_level_recovery() {
    let src = "fn helper():\n\tx = obj.field{x=1}\ny = obj.other{x=1}\n";
    let (_, diags) = public_diags(src);
    assert_eq!(diags.len(), 2, "unexpected diagnostics: {diags:?}");
    assert!(diags.iter().any(|diag| {
        diag.message == postfix_error("{", true) && diag.span.start == src.find('{').unwrap()
    }));
    assert!(diags.iter().any(|diag| {
        diag.message == postfix_error("{", false) && diag.span.start == src.rfind('{').unwrap()
    }));
}

#[test]
fn rejected_nested_payload_diagnostics_are_suppressed() {
    for src in [
        "fn main():\n\tx = obj.field{value=missing(named=1, other=2)}\n",
        "fn main():\n\tx = obj.field missing(named=1, other=2)\n",
    ] {
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].code, ryo_core::diag::DiagCode::ParseError);
        assert!(diags[0].message.starts_with("found '"));
    }
}

#[test]
fn rejected_brace_uses_dedent_inside_match_and_catch() {
    let match_expected = "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', something else, '<dedent>', '+=', '-=', '*=', '/=', '%=', or '='";
    let catch_expected = "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', something else, '<dedent>', '+=', '-=', '*=', '/=', '%=', '=', or '!'";
    let try_expected = "found '{' expected '(', '.', '[', 'catch', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', something else, or '<dedent>'";
    let delimited_expected = "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ',', or ')'";
    let ordinary_expected = postfix_error("{", true);
    for (src, expected) in [
        ("match 1:\n\t1: obj.field{x=1}\n\t_: 0\n", match_expected),
        (
            "match 1:\n\t1: identity(obj.field{x=1})\n\t_: 0\n",
            delimited_expected,
        ),
        (
            "value = try match 1:\n\t1: obj.field{x=1}\n\t_: 0\n",
            match_expected,
        ),
        (
            "value = f() catch:\n\tNotFound: obj.field{x=1}\n\t_: 0\n",
            catch_expected,
        ),
        (
            "value = f() catch as err:\n\tnot obj.field{x=1}\n",
            ordinary_expected.as_str(),
        ),
        (
            "value = f() catch as err:\n\ttry obj.field{x=1}\n",
            try_expected,
        ),
        (
            "fn main():\n\tmatch 1:\n\t\t1: obj.field{x=1}\n\t\t_: 0\n",
            match_expected,
        ),
    ] {
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].message, expected, "{src}");
    }
}

#[test]
fn rejected_recovery_preserves_delimited_expectations() {
    for (src, found) in [
        ("fn main():\n\tx = identity(obj.field{x=1})\n", "{"),
        ("fn main():\n\tx = (obj.field 1)\n", "1"),
    ] {
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(
            diags[0].message,
            format!(
                "found '{found}' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ',', or ')'"
            )
        );
    }
}

#[test]
fn rejected_recovery_distinguishes_slice_bound_expectations() {
    for (src, expected) in [
        (
            "fn main():\n\tx = arr[obj.field{x=1}]\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ':', or ']'",
        ),
        (
            "fn main():\n\tx = arr[0:obj.field{x=1}]\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', or ']'",
        ),
    ] {
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].message, expected);
    }
}

#[test]
fn try_delimiters_do_not_inherit_catch() {
    for (src, expected) in [
        (
            "fn main():\n\tx = try identity(obj.field{x=1})\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ',', or ')'",
        ),
        (
            "fn main():\n\tx = try arr[obj.field{x=1}]\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ':', or ']'",
        ),
    ] {
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].message, expected);
        assert!(!diags[0].message.contains("'catch'"));
    }
}

#[test]
fn rejected_recovery_preserves_condition_terminators() {
    for (src, expected) in [
        (
            "match obj.field{x=1}:\n\t_: 0\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', or ':'",
        ),
        (
            "fn main():\n\tif obj.field{x=1}:\n\t\tx = 0\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ':', or something else",
        ),
        (
            "fn main():\n\twhile obj.field{x=1}:\n\t\tx = 0\n",
            "found '{' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ':', or something else",
        ),
    ] {
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].message, expected);
    }
}

#[test]
fn rejected_missing_parens_preserves_outer_separators() {
    let call_src = "fn main():\n\tx = identity(obj.field 1, 2)\n";
    let (ok, ast, errs, _pool) = lex_and_parse_recovering(call_src);
    assert!(ok);
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    let main = fn_def(&ast, only_stmt(&ast));
    let value = assign_value(&ast, fn_body(&ast, main)[0]);
    let ExprKind::ErrorConstruct(call) = ast.expr(value).kind else {
        panic!("expected direct call, got {:?}", ast.expr(value).kind);
    };
    let args = call.args.expect("call arguments");
    let args = ast.expr_list(args.positional.expect("positional arguments"));
    assert_eq!(args.len(), 2);
    let first = variant_construct(&ast, args[0]);
    assert_eq!(first.recovery, CandidateRecovery::RejectedSyntax);
    assert!(matches!(
        ast.expr(args[1]).kind,
        ExprKind::Literal(Literal::Int(2))
    ));
    let (_, call_diags) = public_diags(call_src);
    assert_eq!(
        call_diags.len(),
        1,
        "unexpected diagnostics: {call_diags:?}"
    );
    assert_eq!(
        call_diags[0].message,
        "found '1' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ',', or ')'"
    );

    let slice_src = "fn main():\n\tx = arr[obj.field 1:2]\n";
    let (ok, ast, errs, _pool) = lex_and_parse_recovering(slice_src);
    assert!(ok);
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    let main = fn_def(&ast, only_stmt(&ast));
    let value = assign_value(&ast, fn_body(&ast, main)[0]);
    let ExprKind::Slice { start, end, .. } = ast.expr(value).kind else {
        panic!("expected slice, got {:?}", ast.expr(value).kind);
    };
    let candidate = variant_construct(&ast, start.expect("slice start"));
    assert_eq!(candidate.recovery, CandidateRecovery::RejectedSyntax);
    assert!(matches!(
        ast.expr(end.expect("slice end")).kind,
        ExprKind::Literal(Literal::Int(2))
    ));
    let (_, slice_diags) = public_diags(slice_src);
    assert_eq!(
        slice_diags.len(),
        1,
        "unexpected diagnostics: {slice_diags:?}"
    );
    assert_eq!(
        slice_diags[0].message,
        "found '1' expected '(', '.', '[', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', ':', or ']'"
    );
}

#[test]
fn rejected_recovery_preserves_try_expectations() {
    let (_, diags) = public_diags("fn main():\n\tx = try obj.field{x=1}\n");
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(
        diags[0].message,
        "found '{' expected '(', '.', '[', 'catch', '*', '/', '%', '+', '-', '<=', '>=', '<', '>', '==', '!=', 'and', 'or', something else, or '<dedent>'"
    );
}

#[test]
fn nested_match_restores_top_level_recovery_context() {
    let src = "value = (match 1:\n\t1: 0\n\t_: 1\n) + obj.field{x=1}\n";
    let (_, diags) = public_diags(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].message, postfix_error("{", false));
}

#[test]
fn rejected_missing_parens_preserves_catch_continuation() {
    let src = "fn main():\n\tx = obj.field 1 catch:\n\t\tNotFound: 0\n\t\t_: 1\n";
    let (ok, ast, errs, _pool) = lex_and_parse_recovering(src);
    assert!(ok, "recovery must produce a partial program");
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    let main = fn_def(&ast, only_stmt(&ast));
    let value = assign_value(&ast, fn_body(&ast, main)[0]);
    let ExprKind::Catch(catch) = ast.expr(value).kind else {
        panic!("expected catch expression, got {:?}", ast.expr(value).kind);
    };
    let candidate = variant_construct(&ast, catch.operand);
    assert_eq!(candidate.recovery, CandidateRecovery::RejectedSyntax);

    let (_, diags) = public_diags(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].message, postfix_error("1", true));
}

#[test]
fn recovery_uses_receiver_name_not_variant_name() {
    for (src, missing_parens) in [("Url.parse{value=1}\n", false), ("Url.parse 1\n", true)] {
        let (ok, ast, errs, _pool) = lex_and_parse_recovering(src);
        assert!(ok);
        let candidate = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
        assert_eq!(candidate.recovery, CandidateRecovery::None);
        if missing_parens {
            assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
            assert!(matches!(
                errs[0].reason(),
                RichReason::Custom(ParseDiag::MissingArgListOnVariant { .. })
            ));
        } else {
            assert!(errs.is_empty(), "unexpected diagnostics: {errs:?}");
        }
    }

    for src in ["obj.Field{value=1}\n", "obj.Field 1\n"] {
        let (ok, ast, errs, _pool) = lex_and_parse_recovering(src);
        assert!(ok);
        assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
        let candidate = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
        assert_eq!(candidate.recovery, CandidateRecovery::RejectedSyntax);
        let found = if src.contains('{') { "{" } else { "1" };
        let (_, diags) = public_diags(src);
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        assert_eq!(diags[0].message, postfix_error(found, false));
    }
}

#[test]
fn mixed_payload_kinds_are_a_syntax_error() {
    // The first payload element decides the kind; mixing named and
    // tuple elements fails the line.
    let (_ok, _ast, errs, _pool) =
        lex_and_parse_recovering("enum Bad:\n\tCircle(float, radius: float)\n");
    assert!(
        errs.iter()
            .any(|e| { matches!(e.reason(), RichReason::ExpectedFound { .. }) }),
        "expected a generic parse error for the mixed payload, got: {errs:?}"
    );
}

#[test]
fn derive_eq_before_enum_parses() {
    // I-193 slice: attributes now accept enum definitions, not just
    // structs. `#[derive(Eq)]` carries over; `#[repr(C)]` does not
    // (Enums carry no repr bit).
    let (ast, _pool) = lex_and_parse("#[derive(Eq)]\nenum Color:\n\tRed\n").unwrap();
    let def = enum_def(&ast, only_stmt(&ast));
    assert!(def.attrs.derive_eq);
    assert_eq!(ast.enum_variants(def.variants).len(), 1);
}

#[test]
fn misplaced_attribute_before_fn_is_still_rejected() {
    // Widened placement still refuses functions; the E0108 note text
    // ("struct and enum definitions") is pinned end-to-end in
    // ryo-driver's pipeline tests.
    let (ok, _ast, errs, _pool) =
        lex_and_parse_recovering("#[derive(Eq)]\nfn f():\n\tpass_through = 1\n");
    assert!(ok, "recovery must produce a partial program");
    assert_eq!(
        errs.len(),
        1,
        "expected exactly the misplaced-attribute diagnostic: {errs:?}"
    );
    assert!(
        matches!(
            errs[0].reason(),
            RichReason::Custom(ParseDiag::MisplacedAttribute)
        ),
        "expected MisplacedAttribute, got {:?}",
        errs[0].reason()
    );
}

#[test]
fn repr_c_on_enum_is_rejected() {
    // M11 rejects `#[repr(C)]` on enums; the diagnostic names the
    // allowed attribute. The declaration still builds (recovery by
    // diagnostic) so the rest of the file parses.
    let (ok, ast, errs, _pool) = lex_and_parse_recovering("#[repr(C)]\nenum Color:\n\tRed\n");
    assert!(ok, "recovery must produce a partial program");
    assert_eq!(errs.len(), 1, "expected exactly one diagnostic: {errs:?}");
    match errs[0].reason() {
        RichReason::Custom(pd @ ParseDiag::ReprCOnEnum) => {
            assert!(
                pd.to_string().contains("derive(Eq)"),
                "diagnostic should name the allowed attribute, got: {pd}"
            );
        }
        other => panic!("expected ReprCOnEnum, got {other:?}"),
    }
    let def = enum_def(&ast, only_stmt(&ast));
    assert!(!def.attrs.derive_eq);
}

#[test]
fn repr_c_on_struct_still_parses() {
    // The enum rejection must not disturb the struct form.
    let (ast, _pool) = lex_and_parse("#[repr(C)]\nstruct Point:\n\tx: int\n").unwrap();
    match &ast.stmt(only_stmt(&ast)).kind {
        StmtKind::StructDef(def) => assert!(def.attrs.repr_c),
        other => panic!("expected StructDef, got {other:?}"),
    }
}

#[test]
fn variant_construct_positional_with_nested_call_keeps_single_arg() {
    // I-205: a call inside a positional arg writes `expr_lists` while
    // the enclosing list is gathered. The sealed list must contain
    // exactly the written args — the nested call's own args must not
    // interleave into it.
    let (ast, pool) = lex_and_parse("Opt.Some(int_to_str(7))\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(c.enum_name.name), "Opt");
    let args = c.args.expect("construct carries args");
    let args = ast.expr_list(args.positional.expect("paren form is positional"));
    assert_eq!(
        args.len(),
        1,
        "one written arg; the nested call's args must not leak in"
    );
    // The single arg is the call node, and its own arg list is intact.
    match &ast.expr(args[0]).kind {
        ExprKind::ErrorConstruct(candidate) => {
            assert_eq!(pool.str(candidate.name.name), "int_to_str");
            assert_eq!(candidate.recovery, CandidateRecovery::UnqualifiedName);
            let inner = candidate
                .args
                .and_then(|args| args.positional)
                .expect("nested call arguments");
            let inner_args = ast.expr_list(inner);
            assert_eq!(inner_args.len(), 1);
            assert!(matches!(
                ast.expr(inner_args[0]).kind,
                ExprKind::Literal(Literal::Int(7))
            ));
        }
        other => panic!("expected the arg to be the call node, got {other:?}"),
    }
}

#[test]
fn variant_construct_positional_with_nested_struct_literal_keeps_single_arg() {
    // The original I-205 repro shape: the positional arg is a struct
    // literal whose field value contains a call. The outer list must
    // seal at exactly one entry; the struct literal's init list is a
    // separate sealed range.
    let (ast, pool) = lex_and_parse("Note.Info(Msg{text=int_to_str(7)})\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    let args = c.args.expect("construct carries args");
    let args = ast.expr_list(args.positional.expect("paren form is positional"));
    assert_eq!(args.len(), 1, "one written arg, got {:?}", args);
    match &ast.expr(args[0]).kind {
        ExprKind::StructLiteral(lit) => {
            assert_eq!(pool.str(lit.name.expect("named literal").name), "Msg");
            let inits = ast.struct_field_inits(lit.fields);
            assert_eq!(inits.len(), 1);
            assert_eq!(pool.str(inits[0].0), "text");
            assert!(
                matches!(ast.expr(inits[0].1).kind, ExprKind::ErrorConstruct(_)),
                "field value is the call, not the interleaved int"
            );
        }
        other => panic!("expected the arg to be the struct literal, got {other:?}"),
    }
}

#[test]
fn variant_construct_named_with_nested_named_construct_keeps_written_pairs() {
    // I-205 (named arm): a nested named variant construction inside an
    // init value writes `struct_field_inits`; the sealed outer list
    // must contain exactly the written pairs, with the nested pairs on
    // their own sealed range.
    let (ast, pool) = lex_and_parse("Outer.Inner{value=Note.Info{text=int_to_str(7)}}\n").unwrap();
    let c = variant_construct(&ast, expr_stmt(&ast, only_stmt(&ast)));
    assert_eq!(pool.str(c.enum_name.name), "Outer");
    assert_eq!(pool.str(c.variant.name), "Inner");
    let args = c.args.expect("construct carries args");
    let named = args.named.expect("brace form is named");
    assert!(args.positional.is_none());
    let inits = ast.struct_field_inits(named);
    assert_eq!(
        inits.len(),
        1,
        "one written pair; nested init pairs must not leak in"
    );
    assert_eq!(pool.str(inits[0].0), "value");
    match &ast.expr(inits[0].1).kind {
        ExprKind::VariantConstruct(inner) => {
            assert_eq!(pool.str(inner.enum_name.name), "Note");
            let inner_args = inner.args.expect("inner construct carries args");
            let inner_inits = ast.struct_field_inits(inner_args.named.expect("brace form"));
            assert_eq!(inner_inits.len(), 1);
            assert_eq!(pool.str(inner_inits[0].0), "text");
        }
        other => panic!("expected the value to be the nested construct, got {other:?}"),
    }
}
#[test]
fn named_arg_in_parens_method_flavor() {
    // `f(a=b)`: a plain call's parens are positional — the method
    // flavor fires once, no names attached.
    let (ok, _ast, errs, _pool) = lex_and_parse_recovering("fn main():\n\tf(a=b)\n");
    assert!(ok, "recovery should still produce a partial program");
    assert_eq!(
        errs.len(),
        1,
        "expected exactly the named-arg diagnostic: {errs:?}"
    );
    match errs[0].reason() {
        RichReason::Custom(ParseDiag::NamedArgInParens { enum_name, variant }) => {
            assert!(
                enum_name.is_none() && variant.is_none(),
                "method flavor carries no names"
            );
        }
        other => panic!("expected NamedArgInParens, got {other:?}"),
    }
    assert_eq!(
        errs[0].reason().to_string(),
        "named arguments are not supported — pass arguments positionally"
    );
}

#[test]
fn named_arg_in_parens_enum_flavor() {
    // Parsing preserves named fields until AstGen can distinguish an
    // enum from an error family. Enums recover this shape positionally.
    let (ok, ast, errs, pool) =
        lex_and_parse_recovering("enum Shape:\n\tCircle(float)\nShape.Circle(radius=5.0)\n");
    assert!(ok, "recovery should still produce a partial program");
    assert!(errs.is_empty(), "diagnostics are deferred: {errs:?}");
    let stmt = ast.top_level_stmts()[1];
    let construct = variant_construct(&ast, expr_stmt(&ast, stmt));
    let args = construct.args.expect("constructor arguments");
    assert!(args.named_parens);
    let fields = ast.struct_field_inits(args.named.expect("named fields"));
    assert_eq!(fields.len(), 1);
    assert_eq!(pool.str(fields[0].0), "radius");

    lex_and_parse("enum Shape:\n\tCircle(float)\nfn main():\n\tx = Shape.Circle(5.0)\n")
        .expect("positional spelling must still parse");
}

#[test]
fn named_arg_recovery_leaves_equality_args_unaffected() {
    // `f(a == b)`: `==` is a single token, so the `Ident =` recovery
    // cannot fire; the argument parses as an ordinary comparison.
    let (_ast, _pool) = lex_and_parse("fn main():\n\tf(a == b)\n")
        .expect("equality inside an arg list must parse unchanged");
}

#[test]
fn missing_parens_construct_recovers_as_payload_arg() {
    // `x = Shape.Circle 5.0` (E0126): the trailing same-line
    // expression is recovered as the payload argument, so the
    // statement still declares `x` and exactly one diagnostic fires.
    let (ok, ast, errs, pool) = lex_and_parse_recovering(
        "enum Shape:\n\tCircle(float)\nfn main():\n\tx = Shape.Circle 5.0\n",
    );
    assert!(ok, "recovery should still produce a partial program");
    assert_eq!(
        errs.len(),
        1,
        "expected exactly the missing-parens diagnostic: {errs:?}"
    );
    match errs[0].reason() {
        RichReason::Custom(ParseDiag::MissingArgListOnVariant { enum_name, variant }) => {
            assert_eq!(pool.str(*enum_name), "Shape");
            assert_eq!(pool.str(*variant), "Circle");
        }
        other => panic!("expected MissingArgListOnVariant, got {other:?}"),
    }
    // The recovered initializer is `Shape.Circle(5.0)`.
    let stmts = ast.top_level_stmts();
    let main = fn_body(&ast, fn_def(&ast, stmts[1]));
    let value = match &ast.stmt(main[0]).kind {
        StmtKind::AssignOrDecl { value, .. } => *value,
        other => panic!("expected AssignOrDecl, got {other:?}"),
    };
    let c = variant_construct(&ast, value);
    let args = c.args.expect("construct carries args");
    let positional = ast.expr_list(args.positional.expect("paren form is positional"));
    assert_eq!(positional.len(), 1);
}

#[test]
fn missing_parens_recovery_yields_to_binary_continuation() {
    // `x = CFG.size - 1` on an uppercase-named value: `-` continues
    // the binary expression, so the missing-parens recovery must not
    // claim it (that rewrote the subtraction into a phantom
    // construct). The parse stays a subtraction over a field access
    // with no diagnostic.
    let (ast, pool) = lex_and_parse("fn main():\n\tx = CFG.size - 1\n")
        .expect("binary minus after a field access must parse cleanly");
    let f = fn_def(&ast, only_stmt(&ast));
    let init = assign_value(&ast, fn_body(&ast, f)[0]);
    match ast.expr(init).kind {
        ExprKind::BinaryOp(lhs, BinaryOperator::Sub, rhs) => {
            let (object, field) = field_access(&ast, lhs);
            assert_eq!(pool.str(field.name), "size");
            assert!(matches!(ast.expr(object).kind, ExprKind::Ident(_)));
            assert!(matches!(
                ast.expr(rhs).kind,
                ExprKind::Literal(Literal::Int(1))
            ));
        }
        other => panic!("expected BinaryOp, got {other:?}"),
    }
}

#[test]
fn positional_values_in_braces_recover_with_targeted_diag() {
    // `Shape.Rectangle{1.0, 2.0}` (E0127): values without `name =`
    // are recovered as positional arguments.
    let (ok, ast, errs, pool) = lex_and_parse_recovering(
        "enum Shape:\n\tRectangle(width: float, height: float)\nfn main():\n\tx = Shape.Rectangle{1.0, 2.0}\n",
    );
    assert!(ok, "recovery should still produce a partial program");
    assert_eq!(
        errs.len(),
        1,
        "expected exactly the brace-form diagnostic: {errs:?}"
    );
    match errs[0].reason() {
        RichReason::Custom(ParseDiag::PositionalArgsInBraces { enum_name }) => {
            assert_eq!(pool.str(*enum_name), "Shape");
        }
        other => panic!("expected PositionalArgsInBraces, got {other:?}"),
    }
    let stmts = ast.top_level_stmts();
    let main = fn_body(&ast, fn_def(&ast, stmts[1]));
    let value = match &ast.stmt(main[0]).kind {
        StmtKind::AssignOrDecl { value, .. } => *value,
        other => panic!("expected AssignOrDecl, got {other:?}"),
    };
    let c = variant_construct(&ast, value);
    let args = c.args.expect("construct carries args");
    let positional = ast.expr_list(args.positional.expect("recovered as positional"));
    assert_eq!(positional.len(), 2);
}

#[test]
fn comma_separated_variants_recover_the_line() {
    // `enum Color: Red, Green, Blue` (E0128): the comma form
    // recovers by declaring the variants anyway — one diagnostic,
    // three unit variants.
    let (ok, ast, errs, _pool) =
        lex_and_parse_recovering("enum Color: Red, Green, Blue\nfn main():\n\tpass_through = 1\n");
    assert!(ok, "recovery should still produce a partial program");
    assert_eq!(
        errs.len(),
        1,
        "expected exactly the comma-form diagnostic: {errs:?}"
    );
    assert!(
        matches!(
            errs[0].reason(),
            RichReason::Custom(ParseDiag::CommaSeparatedVariants)
        ),
        "expected CommaSeparatedVariants, got {:?}",
        errs[0].reason()
    );
    let def = enum_def(&ast, ast.top_level_stmts()[0]);
    let variants = ast.enum_variants(def.variants);
    assert_eq!(variants.len(), 3);
    assert!(variants.iter().all(|v| v.payload.kind == VariantKind::Unit));
}

#[test]
fn comma_variant_single_name_keeps_historical_parse() {
    // `enum Color: Red` — a single variant name on the header line
    // (no comma) is NOT the comma form; it keeps its historical
    // failing parse (empty body + Sema's empty-enum diagnostic).
    let (ok, _ast, errs, _pool) = lex_and_parse_recovering("enum Color: Red\n");
    assert!(ok, "recovery should still produce a partial program");
    assert!(
        errs.iter().all(|e| !matches!(
            e.reason(),
            RichReason::Custom(ParseDiag::CommaSeparatedVariants)
        )),
        "comma-form diagnostic must not fire without a comma: {errs:?}"
    );
}
