//! Error declaration, error-union, constructor, try, and catch grammar tests.

use super::tests::*;
use super::*;
use chumsky::error::RichReason;
use ryo_core::types::VariantKind;

fn error_def(ast: &Ast, stmt: StmtId) -> ErrorDef {
    match &ast.stmt(stmt).kind {
        StmtKind::ErrorDef(def) => *def,
        other => panic!("expected ErrorDef, got {other:?}"),
    }
}

fn error_family_def(ast: &Ast, stmt: StmtId) -> ErrorFamilyDef {
    match &ast.stmt(stmt).kind {
        StmtKind::ErrorFamilyDef(def) => *def,
        other => panic!("expected ErrorFamilyDef, got {other:?}"),
    }
}

fn expr_stmt(ast: &Ast, stmt: StmtId) -> ExprId {
    match &ast.stmt(stmt).kind {
        StmtKind::ExprStmt(expr) => *expr,
        other => panic!("expected ExprStmt, got {other:?}"),
    }
}

fn error_construct(ast: &Ast, expr: ExprId) -> ErrorConstruct {
    match ast.expr(expr).kind {
        ExprKind::ErrorConstruct(construct) => construct,
        other => panic!("expected ErrorConstruct, got {other:?}"),
    }
}

fn catch_expr(ast: &Ast, expr: ExprId) -> CatchExpr {
    match ast.expr(expr).kind {
        ExprKind::Catch(catch) => catch,
        other => panic!("expected Catch, got {other:?}"),
    }
}

fn assert_call(ast: &Ast, pool: &InternPool, expr: ExprId, expected: &str) {
    match ast.expr(expr).kind {
        ExprKind::ErrorConstruct(candidate) => {
            assert_eq!(pool.str(candidate.name.name), expected);
            assert_eq!(candidate.recovery, CandidateRecovery::UnqualifiedName);
            assert!(candidate.args.is_some());
        }
        other => panic!("expected Call({expected}), got {other:?}"),
    }
}

#[test]
fn error_family_declaration_parses_members_and_visibility() {
    let (ast, pool) = lex_and_parse(
        "pub errors IoError:\n\tEof\n\tReadFailed(str)\n\tInvalidUtf8(code: int, message: str)\n",
    )
    .unwrap();
    let def = error_family_def(&ast, only_stmt(&ast));
    assert_eq!(pool.str(def.name.name), "IoError");
    assert_eq!(def.visibility, DeclVisibility::Public);

    let members = ast.enum_variants(def.members);
    assert_eq!(members.len(), 3);
    assert_eq!(pool.str(members[0].name.name), "Eof");
    assert_eq!(members[0].payload.kind, VariantKind::Unit);
    assert!(ast.struct_field_decls(members[0].payload.fields).is_empty());

    assert_eq!(pool.str(members[1].name.name), "ReadFailed");
    assert_eq!(members[1].payload.kind, VariantKind::Tuple);
    let tuple_fields = ast.struct_field_decls(members[1].payload.fields);
    assert_eq!(tuple_fields.len(), 1);
    assert_eq!(pool.str(tuple_fields[0].0), "0");
    assert_eq!(pool.str(type_name(&tuple_fields[0].1).0), "str");

    assert_eq!(pool.str(members[2].name.name), "InvalidUtf8");
    assert_eq!(members[2].payload.kind, VariantKind::Named);
    let named_fields = ast.struct_field_decls(members[2].payload.fields);
    assert_eq!(named_fields.len(), 2);
    assert_eq!(pool.str(named_fields[0].0), "code");
    assert_eq!(pool.str(type_name(&named_fields[0].1).0), "int");
    assert_eq!(pool.str(named_fields[1].0), "message");
    assert_eq!(pool.str(type_name(&named_fields[1].1).0), "str");
}

#[test]
fn error_family_declaration_parses_package_and_module_visibility() {
    for (src, expected) in [
        ("package errors IoError:\n\tEof\n", DeclVisibility::Package),
        ("errors IoError:\n\tEof\n", DeclVisibility::Module),
    ] {
        let (ast, _pool) = lex_and_parse(src).unwrap();
        assert_eq!(error_family_def(&ast, only_stmt(&ast)).visibility, expected);
    }
}

#[test]
fn qualified_error_type_paths_parse_as_canonical_names() {
    let src = "fn f() -> IoError.Eof!str:\n\treturn \"x\"\nfn g(err: IoError):\n\treturn\n";
    let (ast, pool) = lex_and_parse(src).unwrap();
    let stmts = ast.top_level_stmts();
    assert_eq!(stmts.len(), 2);

    let f = fn_def(&ast, stmts[0]);
    let TypeExprKind::ErrorUnion {
        error_set,
        success,
        inferred: false,
    } = f.return_type.expect("return type").kind
    else {
        panic!("expected an explicit error union");
    };
    let errors = ast.type_expr_list(error_set);
    assert_eq!(errors.len(), 1);
    assert_eq!(pool.str(type_name(&errors[0]).0), "IoError.Eof");
    assert_eq!(pool.str(type_name(&ast.type_expr(success)).0), "str");
    let path_start = src.find("IoError.Eof").unwrap();
    assert_eq!(errors[0].span.start, path_start);
    assert_eq!(errors[0].span.end, path_start + "IoError.Eof".len());

    let g = fn_def(&ast, stmts[1]);
    assert_eq!(g.params.len(), 1);
    assert_eq!(
        pool.str(type_name(&g.params[0].type_annotation).0),
        "IoError"
    );
}

#[test]
fn error_family_empty_body_has_dedicated_diagnostic() {
    let (_ok, _ast, errs, _pool) = lex_and_parse_recovering("errors IoError:\n");
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    assert!(matches!(
        errs[0].reason(),
        RichReason::Custom(ParseDiag::Message(message))
            if message == "error family 'IoError' must declare at least one member"
    ));
}

#[test]
fn error_family_members_reject_visibility_modifiers() {
    for keyword in ["pub", "package"] {
        let src = format!("errors IoError:\n\t{keyword} Eof\n");
        let (_ok, ast, errs, _pool) = lex_and_parse_recovering(&src);
        let diagnostic = errs
            .iter()
            .find(|err| {
                matches!(
                    err.reason(),
                    RichReason::Custom(ParseDiag::Message(message))
                        if message == "error family members cannot have visibility modifiers"
                )
            })
            .unwrap_or_else(|| panic!("missing diagnostic for {keyword}: {errs:?}"));
        let modifier_start = src.find(keyword).unwrap();
        assert_eq!(diagnostic.span().start, modifier_start);
        assert_eq!(diagnostic.span().end, modifier_start + keyword.len());
        assert!(matches!(ast.stmt(only_stmt(&ast)).kind, StmtKind::Error));
    }
}

#[test]
fn error_family_declaration_lowers_cleanly() {
    let (ast, mut pool) = lex_and_parse("errors IoError:\n\tEof\n").unwrap();
    let mut sink = ryo_core::diag::DiagSink::new();
    let _ = crate::astgen::generate(&ast, &mut pool, &mut sink);
    let diags = sink.into_diags();
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
}

#[test]
fn error_declarations_parse_all_payload_forms() {
    let (ast, pool) = lex_and_parse(
        "error Timeout\nerror NotFound(str)\nerror HttpError(status: int, message: str,)\n",
    )
    .unwrap();
    let stmts = ast.top_level_stmts();
    assert_eq!(stmts.len(), 3);

    let unit = error_def(&ast, stmts[0]);
    assert_eq!(pool.str(unit.name.name), "Timeout");
    assert_eq!(unit.payload.kind, VariantKind::Unit);
    assert!(ast.struct_field_decls(unit.payload.fields).is_empty());

    let tuple = error_def(&ast, stmts[1]);
    assert_eq!(pool.str(tuple.name.name), "NotFound");
    assert_eq!(tuple.payload.kind, VariantKind::Tuple);
    let fields = ast.struct_field_decls(tuple.payload.fields);
    assert_eq!(fields.len(), 1);
    assert_eq!(pool.str(fields[0].0), "0");
    assert_eq!(pool.str(type_name(&fields[0].1).0), "str");

    let named = error_def(&ast, stmts[2]);
    assert_eq!(pool.str(named.name.name), "HttpError");
    assert_eq!(named.payload.kind, VariantKind::Named);
    let fields = ast.struct_field_decls(named.payload.fields);
    assert_eq!(fields.len(), 2);
    assert_eq!(pool.str(fields[0].0), "status");
    assert_eq!(pool.str(type_name(&fields[0].1).0), "int");
    assert_eq!(pool.str(fields[1].0), "message");
    assert_eq!(pool.str(type_name(&fields[1].1).0), "str");
}

#[test]
fn lowercase_error_declaration_is_rejected_at_its_name() {
    let src = "error timeout\n";
    let (_ok, _ast, errs, _pool) = lex_and_parse_recovering(src);
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    assert_eq!(errs[0].span().start, 6);
    assert_eq!(errs[0].span().end, 13);
    assert!(matches!(
        errs[0].reason(),
        RichReason::Custom(ParseDiag::Message(message))
            if message == "error declaration names must use PascalCase"
    ));
}

#[test]
fn error_declaration_duplicate_payload_fields_survive_for_sema() {
    let (ast, pool) = lex_and_parse("error Duplicate(field: int, field: str)\n").unwrap();
    let def = error_def(&ast, only_stmt(&ast));
    let fields = ast.struct_field_decls(def.payload.fields);
    assert_eq!(fields.len(), 2);
    assert_eq!(pool.str(fields[0].0), "field");
    assert_eq!(pool.str(fields[1].0), "field");
}

#[test]
fn error_declaration_rejects_missing_and_mixed_payloads() {
    assert!(lex_and_parse("error Missing(\n").is_err());
    assert!(lex_and_parse("error Mixed(first: int, str)\n").is_err());
    assert!(lex_and_parse("error Mixed(str, first: int)\n").is_err());
}

#[test]
fn explicit_and_inferred_error_union_types_parse() {
    let (ast, pool) = lex_and_parse(
        "fn one() -> IoError!str:\n\treturn \"x\"\n\
         fn two() -> (IoError | ParseError)!Data:\n\treturn data\n\
         fn three() -> (IoError)!int:\n\treturn 1\n\
         fn four() -> !bool:\n\treturn true\n",
    )
    .unwrap();
    let stmts = ast.top_level_stmts();
    assert_eq!(stmts.len(), 4);

    let one = fn_def(&ast, stmts[0]);
    let TypeExprKind::ErrorUnion {
        error_set,
        success,
        inferred,
    } = one.return_type.expect("return type").kind
    else {
        panic!("expected an explicit error union");
    };
    assert!(!inferred);
    let errors = ast.type_expr_list(error_set);
    assert_eq!(errors.len(), 1);
    assert_eq!(pool.str(type_name(&errors[0]).0), "IoError");
    assert_eq!(pool.str(type_name(&ast.type_expr(success)).0), "str");

    let two = fn_def(&ast, stmts[1]);
    let TypeExprKind::ErrorUnion {
        error_set,
        success,
        inferred,
    } = two.return_type.expect("return type").kind
    else {
        panic!("expected a grouped error union");
    };
    assert!(!inferred);
    let errors = ast.type_expr_list(error_set);
    assert_eq!(errors.len(), 2);
    assert_eq!(pool.str(type_name(&errors[0]).0), "IoError");
    assert_eq!(pool.str(type_name(&errors[1]).0), "ParseError");
    assert_eq!(pool.str(type_name(&ast.type_expr(success)).0), "Data");

    let three = fn_def(&ast, stmts[2]);
    let TypeExprKind::ErrorUnion { error_set, .. } = three.return_type.expect("return type").kind
    else {
        panic!("expected a parenthesized single-error union");
    };
    assert_eq!(ast.type_expr_list(error_set).len(), 1);

    let four = fn_def(&ast, stmts[3]);
    let TypeExprKind::ErrorUnion {
        error_set,
        success,
        inferred,
    } = four.return_type.expect("return type").kind
    else {
        panic!("expected an inferred error union");
    };
    assert!(inferred);
    assert!(ast.type_expr_list(error_set).is_empty());
    assert_eq!(pool.str(type_name(&ast.type_expr(success)).0), "bool");
}

#[test]
fn error_constructor_candidates_parse_unit_positional_and_named_forms() {
    let (ast, pool) =
        lex_and_parse("Timeout\nNotFound(\"missing\")\nHttpError(status=404)\n").unwrap();
    let stmts = ast.top_level_stmts();

    let unit = error_construct(&ast, expr_stmt(&ast, stmts[0]));
    assert_eq!(pool.str(unit.name.name), "Timeout");
    assert!(unit.args.is_none());

    let positional = error_construct(&ast, expr_stmt(&ast, stmts[1]));
    assert_eq!(pool.str(positional.name.name), "NotFound");
    let args = positional.args.expect("positional args");
    assert_eq!(ast.expr_list(args.positional.expect("paren list")).len(), 1);
    assert!(args.named.is_none());

    let named = error_construct(&ast, expr_stmt(&ast, stmts[2]));
    assert_eq!(pool.str(named.name.name), "HttpError");
    let args = named.args.expect("named args");
    assert!(args.positional.is_none());
    let fields = ast.struct_field_inits(args.named.expect("named list"));
    assert_eq!(fields.len(), 1);
    assert_eq!(pool.str(fields[0].0), "status");
    assert_int_lit(&ast, fields[0].1, 404);
}

#[test]
fn named_parens_are_only_valid_on_error_constructor_candidates() {
    lex_and_parse("Foo(x=1)\n").expect("uppercase candidate accepts named parens");

    let (ok, _ast, errs, _pool) = lex_and_parse_recovering("foo(x=1)\n");
    assert!(ok);
    assert_eq!(
        errs.len(),
        1,
        "expected the named-argument diagnostic: {errs:?}"
    );
    assert!(matches!(
        errs[0].reason(),
        RichReason::Custom(ParseDiag::NamedArgInParens {
            enum_name: None,
            variant: None,
        })
    ));
}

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

#[test]
fn hidden_ok_and_err_source_syntax_is_rejected() {
    for src in [
        "Ok\n",
        "Err\n",
        "Ok(1)\n",
        "Err(1)\n",
        "match value:\n\tOk(_): 0\n",
        "match value:\n\tErr(_): 0\n",
    ] {
        assert!(
            lex_and_parse(src).is_err(),
            "hidden alternative accepted: {src}"
        );
    }
}

#[test]
fn catch_as_parses_direct_arms() {
    let (ast, pool) =
        lex_and_parse("value = find_user() catch as err:\n\tNotFound: \"unknown\"\n\t_: err\n")
            .unwrap();
    let catch = catch_expr(&ast, decl_init(&ast));
    assert_call(&ast, &pool, catch.operand, "find_user");
    assert_eq!(pool.str(catch.binding.expect("error binding").name), "err");
    let CatchBody::Arms(list) = catch.body else {
        panic!("expected direct catch arms");
    };
    let arms = ast.match_arms(list);
    assert_eq!(arms.len(), 2);
    assert!(matches!(
        ast.pattern(arms[0].pattern).kind,
        PatternKind::Variant {
            enum_name: None,
            variant,
            ..
        } if pool.str(variant) == "NotFound"
    ));
    assert!(matches!(
        ast.pattern(arms[1].pattern).kind,
        PatternKind::Wildcard
    ));
}

#[test]
fn catch_as_parses_nested_match_handler() {
    let (ast, pool) = lex_and_parse(
        "value = find_user() catch as err:\n\tmatch err:\n\t\tNotFound: 0\n\t\t_: 1\n",
    )
    .unwrap();
    let catch = catch_expr(&ast, decl_init(&ast));
    assert_eq!(pool.str(catch.binding.expect("error binding").name), "err");
    let CatchBody::Handler(MatchArmBody::Expr(handler)) = catch.body else {
        panic!("expected a nested match handler");
    };
    let ExprKind::Match { scrutinee, arms } = ast.expr(handler).kind else {
        panic!("expected the handler to be a match expression");
    };
    let ExprKind::ErrorConstruct(scrutinee_candidate) = ast.expr(scrutinee).kind else {
        panic!("expected a bare-name scrutinee candidate");
    };
    assert_eq!(pool.str(scrutinee_candidate.name.name), "err");
    assert_eq!(
        scrutinee_candidate.recovery,
        CandidateRecovery::UnqualifiedName
    );
    assert!(scrutinee_candidate.args.is_none());
    assert_eq!(ast.match_arms(arms).len(), 2);
}

#[test]
fn catch_as_parses_ordinary_handler() {
    let (ast, _pool) = lex_and_parse("value = f() catch as err:\n\t0\n").unwrap();
    let catch = catch_expr(&ast, decl_init(&ast));
    let CatchBody::Handler(MatchArmBody::Expr(handler)) = catch.body else {
        panic!("expected an ordinary expression handler");
    };
    assert_int_lit(&ast, handler, 0);
}

#[test]
fn bare_catch_parses_only_direct_arms() {
    let (ast, _pool) = lex_and_parse("value = f() catch:\n\tNotFound: 0\n").unwrap();
    let catch = catch_expr(&ast, decl_init(&ast));
    assert!(catch.binding.is_none());
    let CatchBody::Arms(arms) = catch.body else {
        panic!("expected direct arms on bare catch");
    };
    assert_eq!(ast.match_arms(arms).len(), 1);

    assert!(lex_and_parse("value = f() catch:\n\t0\n").is_err());
}

#[test]
fn bare_catch_handler_offers_wildcard_and_shared_binding_choices() {
    let (_ok, _ast, errs, _pool) = lex_and_parse_recovering("value = f() catch:\n\t0\n");
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    assert!(matches!(
        errs[0].reason(),
        RichReason::Custom(ParseDiag::Message(message))
            if message == "bare catch requires direct error arms. Use a wildcard direct arm (`_: 0`) for binding-free handling, or `catch as err:` when shared error access is needed"
    ));
}

#[test]
fn malformed_catch_binding_has_a_catch_specific_diagnostic() {
    let src = "value = f() catch err:\n\t_: 0\n";
    let (_ok, _ast, errs, _pool) = lex_and_parse_recovering(src);
    assert_eq!(errs.len(), 1, "unexpected diagnostics: {errs:?}");
    let binding_start = src.find("err").expect("catch binding");
    assert_eq!(errs[0].span().start, binding_start);
    assert_eq!(errs[0].span().end, binding_start + 3);
    assert!(matches!(
        errs[0].reason(),
        RichReason::Custom(ParseDiag::Message(message))
            if message == "expected 'as <name>:' or ':' after 'catch'"
    ));
}

#[test]
fn non_exhaustive_catch_fallback_is_rejected() {
    let (ok, ast, errs, _pool) = lex_and_parse_recovering("value = f() catch 0\n");
    assert!(ok);
    assert!(!errs.is_empty());
    assert!(matches!(ast.stmt(only_stmt(&ast)).kind, StmtKind::Error));
}

#[test]
fn try_and_catch_have_narrow_operands() {
    // `try f() + g()` is BinaryOp(Try(Call(f)), +, Call(g)).
    // `f() + g() catch as e: ...` is BinaryOp(Call(f), +, Catch(Call(g), ...)).
    let (ast, pool) =
        lex_and_parse("x = try f() + g()\ny = f() + g() catch as e:\n\t_: 0\n").unwrap();
    let stmts = ast.top_level_stmts();

    let x = var_decl(&ast, stmts[0]).initializer;
    let ExprKind::BinaryOp(lhs, BinaryOperator::Add, rhs) = ast.expr(x).kind else {
        panic!("expected try expression below addition");
    };
    let ExprKind::Try(operand) = ast.expr(lhs).kind else {
        panic!("expected Try on the left of addition");
    };
    assert_call(&ast, &pool, operand, "f");
    assert_call(&ast, &pool, rhs, "g");

    let y = var_decl(&ast, stmts[1]).initializer;
    let ExprKind::BinaryOp(lhs, BinaryOperator::Add, rhs) = ast.expr(y).kind else {
        panic!("expected catch expression below addition");
    };
    assert_call(&ast, &pool, lhs, "f");
    let catch = catch_expr(&ast, rhs);
    assert_call(&ast, &pool, catch.operand, "g");
}

#[test]
fn malformed_catch_recovers_at_next_declaration_without_orphans() {
    // A broken handler followed by `fn next(): ...` leaves a parseable next
    // declaration, one recovered Error statement, and no allocated orphan nodes.
    let (ok, ast, errs, _pool) = lex_and_parse_recovering(
        "broken = f() catch as err:\n\tNotFound:\nfn next():\n\treturn 0\n",
    );
    assert!(ok, "recovery should produce a partial program: {errs:?}");
    assert!(!errs.is_empty());
    let stmts = ast.top_level_stmts();
    assert_eq!(stmts.len(), 2, "expected one Error and one FunctionDef");
    assert!(matches!(ast.stmt(stmts[0]).kind, StmtKind::Error));
    let next = fn_def(&ast, stmts[1]);
    assert_eq!(fn_body(&ast, next).len(), 1);

    let (reachable_exprs, reachable_stmts) = super::arena_tests::reachable_node_counts(&ast);
    assert_eq!(
        reachable_exprs, 1,
        "only next()'s return literal is reachable"
    );
    assert_eq!(
        reachable_stmts, 3,
        "only the Error, FunctionDef, and Return statements are reachable"
    );
    assert_eq!(reachable_exprs + 1, ast.expr_count(), "orphan expressions");
    assert_eq!(reachable_stmts + 1, ast.stmt_count(), "orphan statements");
}
