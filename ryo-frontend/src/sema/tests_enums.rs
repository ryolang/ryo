//! M11 enum sema tests. Harness shared with `tests.rs` via its
//! `pub(super)` helpers (the 2000-line file cap keeps these out of
//! `tests.rs`).

use super::tests::*;
use super::*;
use ryo_core::tir::TirTag;
use ryo_core::types::TypeKind;

#[test]
fn variant_construct_all_three_shapes_type_checks() {
    // (a) unit (via bare `Color.Red` reinterpretation), tuple, and
    // named-field constructions all produce typed EnumLit instructions.
    let src = "enum Color:\n\tRed\n\tGreen\n\nenum Result:\n\tSuccess(int)\n\tError(message: str)\n\nenum Shape:\n\tCircle(float)\n\tRectangle(width: float, height: float)\n\nfn main():\n\tc = Color.Red\n\tr = Result.Success(5)\n\ts = Shape.Circle(5.0)\n\tt = Shape.Rectangle{width=1.0, height=2.0}\n";
    let (tirs, context) = run(src).expect("sema ok");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let expect = [("c", 0usize), ("r", 1), ("s", 1), ("t", 2)];
    for (i, (name, argc)) in expect.iter().enumerate() {
        let decl = main.var_decl_view(stmt_at(main, i));
        let view = main.enum_lit_view(decl.initializer);
        assert!(
            matches!(pool.kind(view.ty), TypeKind::Enum),
            "{name}: initializer must be enum-typed"
        );
        assert_eq!(view.fields().count(), *argc, "{name}: payload arg count");
    }
    // Named construction canonicalizes to declaration order.
    let decl = main.var_decl_view(stmt_at(main, 3));
    let indices: Vec<u32> = main
        .enum_lit_view(decl.initializer)
        .fields()
        .map(|(i, _)| i)
        .collect();
    assert_eq!(indices, vec![0, 1], "named args in declaration order");
}

#[test]
fn unit_variant_access_is_typed_enum_lit() {
    // (b) `Color.Red` parses as a bare FieldAccess; sema reinterprets an
    // unbound uppercase-led object ident as an enum type and the member
    // as a unit variant, lowering to a zero-arg EnumLit.
    let src = "enum Color:\n\tRed\n\tGreen\n\nfn main():\n\tc = Color.Red\n";
    let (tirs, context) = run(src).expect("sema ok");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let decl = main.var_decl_view(stmt_at(main, 0));
    let view = main.enum_lit_view(decl.initializer);
    assert!(matches!(pool.kind(view.ty), TypeKind::Enum));
    assert_eq!(view.variant_index, 0, "Red is the first variant");
    assert_eq!(view.fields().count(), 0, "unit variant carries no args");
    assert_eq!(
        pool.str(pool.enum_view(view.ty).name()),
        "Color",
        "EnumLit type is the Color enum"
    );
}

#[test]
fn variant_construct_payload_type_mismatch_names_variant_and_position() {
    // The wrong-typed positional payload diagnostic names the enum,
    // the variant, and the 1-based argument position — the user wrote
    // a positional argument, not the synthesized "0" field name.
    let src = "enum Shape:\n\tCircle(float)\n\nfn main():\n\ts = Shape.Circle(\"x\")\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::TypeMismatch)
        .expect("payload type mismatch must fire");
    for needle in ["enum 'Shape'", "variant 'Circle'", "positional argument 1"] {
        assert!(
            diag.message.contains(needle),
            "message should name {needle}, got {:?}",
            diag.message
        );
    }
}

#[test]
fn named_variant_positional_construct_is_rejected_with_brace_hint() {
    // Brace Law (D11): `Shape.Rectangle(1.0, 2.0)` — parens on a
    // named-field variant — is one diagnostic naming the enum, the
    // variant, and the brace construction spelling with the declared
    // field names. The in-order brace form stays legal (covered by
    // `variant_construct_all_three_shapes_type_checks`).
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\n\nfn main():\n\ts = Shape.Rectangle(1.0, 2.0)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::PositionalConstructOnNamedVariant)
        .expect("PositionalConstructOnNamedVariant must fire");
    for needle in [
        "enum 'Shape'",
        "variant 'Rectangle'",
        "Shape.Rectangle{width=..., height=...}",
    ] {
        assert!(
            diag.message.contains(needle),
            "message should name {needle}, got {:?}",
            diag.message
        );
    }
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn unit_variant_access_unknown_variant_is_diag() {
    // `Shape.Hexagon` — bare variant access names a variant the enum
    // does not declare.
    let src = "enum Shape:\n\tCircle(float)\n\nfn main():\n\ts = Shape.Hexagon\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownVariant)
        .expect("UnknownVariant must fire");
    assert!(
        diag.message.contains("enum 'Shape'") && diag.message.contains("'Hexagon'"),
        "got {:?}",
        diag.message
    );
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn unknown_variant_construct_reports_exactly_one_diag() {
    // `Shape.Hexagon(1.0)` — the parenthesized unknown-variant path
    // (I-206): sema's UnknownVariant stands alone. The recovery
    // EnumLit is error-typed, so sema adds no phantom missing-fields
    // error naming variant 0 ('Circle'), which the user never wrote.
    let src = "enum Shape:\n\tCircle(float)\n\nfn main():\n\ts = Shape.Hexagon(1.0)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownVariant)
        .expect("UnknownVariant must fire");
    assert!(
        diag.message.contains("enum 'Shape'") && diag.message.contains("'Hexagon'"),
        "got {:?}",
        diag.message
    );
    assert!(
        !any_code(&diags, DiagCode::MissingVariantFields),
        "no phantom missing-fields error: {diags:?}"
    );
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn named_construct_missing_field_names_variant_and_enum() {
    // `Shape.Rectangle{width=1.0}` omits `height`.
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\n\nfn main():\n\ts = Shape.Rectangle{width=1.0}\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::MissingVariantFields)
        .expect("MissingVariantFields must fire");
    for needle in ["enum 'Shape'", "variant 'Rectangle'", "'height'"] {
        assert!(
            diag.message.contains(needle),
            "message should name {needle}, got {:?}",
            diag.message
        );
    }
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn named_construct_duplicate_field_is_caught_by_sema() {
    // Duplicate named args retain their repeated source names in UIR;
    // Sema canonicalizes both to the same declaration field and rejects it.
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\n\nfn main():\n\ts = Shape.Rectangle{width=1.0, width=2.0}\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::DuplicateVariantField)
        .expect("DuplicateVariantField must fire");
    for needle in ["enum 'Shape'", "variant 'Rectangle'", "'width'"] {
        assert!(
            diag.message.contains(needle),
            "message should name {needle}, got {:?}",
            diag.message
        );
    }
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn named_construct_unknown_field_is_diagnosed_by_sema() {
    // A typo'd named field is diagnosed at Sema (UnknownField, E0038)
    // — and stands alone: its source argument remains reachable under
    // ORPHANED_FIELD so Sema analyzes it but binds nothing, and the
    // derived missing-fields error for `width` is suppressed (the
    // construct's shape is untrustworthy, matching the duplicate-field
    // recovery). One diagnostic, naming the typo.
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\n\nfn main():\n\ts = Shape.Rectangle{widht=1.0, height=2.0}\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownField)
        .expect("Sema diagnoses the unknown field name");
    assert!(
        diag.message.contains("'widht'"),
        "message should name the typo, got {:?}",
        diag.message
    );
    assert!(
        !any_code(&diags, DiagCode::MissingVariantFields),
        "no phantom missing-fields follow-up: {diags:?}"
    );
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn named_construct_unknown_field_arg_diagnostics_still_surface() {
    // `{widht=undefined_fn(1)}` — the typo'd field's arg is lowered
    // (ORPHANED_FIELD) so its own diagnostic surfaces alongside the
    // UnknownField, with no missing-fields cascade.
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\n\nfn main():\n\ts = Shape.Rectangle{widht=undefined_fn(1), height=2.0}\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert!(
        any_code(&diags, DiagCode::UnknownField),
        "the typo fires UnknownField: {diags:?}"
    );
    assert!(
        any_code(&diags, DiagCode::UndefinedFunction),
        "the arg's own diagnostic surfaces: {diags:?}"
    );
    assert!(
        !any_code(&diags, DiagCode::MissingVariantFields),
        "no phantom missing-fields follow-up: {diags:?}"
    );
    assert_eq!(diags.len(), 2, "exactly two errors: {diags:?}");
}

#[test]
fn positional_construct_overflow_is_unknown_variant_field() {
    // `Circle(5.0, 3.0)` on a one-field tuple variant: source argument
    // positions stay unresolved in UIR, then Sema rejects the out-of-range
    // index with UnknownVariantField. The message words the extra argument
    // by position, not the synthesized "1" field index.
    let src = "enum Shape:\n\tCircle(float)\n\nfn main():\n\ts = Shape.Circle(5.0, 3.0)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownVariantField)
        .expect("UnknownVariantField must fire");
    for needle in ["'Circle'", "second positional argument", "takes 1"] {
        assert!(
            diag.message.contains(needle),
            "message should name {needle}, got {:?}",
            diag.message
        );
    }
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn derived_enum_equality_lowers_to_enum_eq_and_ne() {
    // (d) `==` / `!=` on a `#[derive(Eq)]` enum lower to EnumEq/EnumNe
    // with bool results, mirroring the StructEq/StructNe gate.
    let src = "#[derive(Eq)] enum R:\n\tS(int)\n\tE(str)\n\nfn main():\n\ta = R.S(1)\n\tb = R.S(2)\n\tc = a == b\n\td = R.E(\"x\")\n\te = R.E(\"y\")\n\tf = d != e\n";
    let (tirs, context) = run(src).expect("sema ok");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let eq = main
        .instructions
        .iter()
        .find(|i| i.tag == TirTag::EnumEq)
        .expect("a == b must lower to an EnumEq inst");
    assert_eq!(eq.ty, pool.bool_(), "EnumEq result must be bool");
    let ne = main
        .instructions
        .iter()
        .find(|i| i.tag == TirTag::EnumNe)
        .expect("d != e must lower to an EnumNe inst");
    assert_eq!(ne.ty, pool.bool_(), "EnumNe result must be bool");
}

#[test]
fn enum_equality_without_derive_requires_eq() {
    // (d) Non-derived enum compared with `==`: the struct-family
    // EqDeriveRequired diagnostic, verbatim message and fix-it note.
    let src = "enum C:\n\tR\n\tG\n\nfn main():\n\tc = C.R\n\td = C.G\n\te = c == d\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::EqDeriveRequired)
        .expect("EqDeriveRequired must fire");
    assert_eq!(diag.message, "binary operator `==` requires `C` to be `Eq`");
    assert!(
        diag.notes
            .iter()
            .any(|n| n.message == "help: add `#[derive(Eq)]` to `C`"),
        "expected the derive fix-it help note; got {:?}",
        diag.notes
    );
}

#[test]
fn print_enum_rewrites_to_debug_repr() {
    // (e) Debug is automatic for enums (no derive): print() admits any
    // enum value and rewrites to print(DebugRepr(arg)) at the TIR
    // level, exactly like the struct/scalar path.
    let src = "enum Color:\n\tRed\n\tGreen\n\nfn main():\n\tprint(Color.Red)\n";
    let (tirs, context) = run(src).expect("sema ok");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    assert!(
        main.instructions.iter().any(|i| i.tag == TirTag::DebugRepr),
        "print(enum) must lower to a DebugRepr inst"
    );
}

#[test]
fn view_typed_payload_field_rejected() {
    // (f) Rule 6: enum payload fields must be owned values, exactly
    // like struct fields — nominal resolution emits ViewFieldType.
    let cases = [
        "enum E:\n\tV(v: strview)\n",
        "enum E:\n\tV(v: bytesview)\n",
        "enum E:\n\tA(x: int)\n\tB(v: strview)\n",
    ];
    for src in cases {
        let (_t, diags, _p) = run_with_errors(src);
        assert!(
            any_code(&diags, DiagCode::ViewFieldType),
            "{src:?}: got {diags:?}"
        );
    }
}

#[test]
fn construct_of_failed_enum_recovers_quietly() {
    // A declared-but-failed enum (E0005 InfiniteSize here) already
    // carries its own diagnostic; both construction forms must recover
    // quietly instead of piling on.
    let src = "enum L:\n\tN(l: L)\n\nfn main():\n\te = L.N\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "expected exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::InfiniteSize);
}

#[test]
fn construct_of_undeclared_name_recovers_as_undefined_variable() {
    // `Shape.Circle(5.0)` where Shape is not a declared enum remains an
    // unresolved candidate. With no value or nominal type named Shape,
    // sema's ordinary undefined-variable diagnostic is the accurate one.
    let src = "fn main():\n\ts = Shape.Circle(5.0)\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "expected exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UndefinedVariable);
    assert!(
        diags[0].message.contains("'Shape'"),
        "got {:?}",
        diags[0].message
    );
}

#[test]
fn payload_variant_as_bare_value_is_type_mismatch() {
    // `Shape.Circle` names a tuple variant, which is a constructor
    // pattern, not a value — sema's judgment call: TypeMismatch
    // (mirroring "wrong thing in value position"), naming both.
    let src = "enum Shape:\n\tCircle(float)\n\nfn main():\n\ts = Shape.Circle\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::TypeMismatch)
        .expect("bare payload-variant access must error");
    assert!(
        diag.message.contains("enum 'Shape'") && diag.message.contains("'Circle'"),
        "got {:?}",
        diag.message
    );
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn struct_name_in_variant_position_is_unknown_enum() {
    // `Point.Red` where Point is a struct: the enum-specific wording
    // beats the misleading "undefined variable: 'Point'".
    let src = "struct Point:\n\tx: int\n\nfn main():\n\tp = Point.Red\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownEnum)
        .expect("UnknownEnum must fire");
    assert!(diag.message.contains("'Point'"), "got {:?}", diag.message);
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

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

#[test]
fn rejected_lowercase_brace_does_not_emit_semantic_cascades() {
    let src = "fn main():\n\tx = obj.field{value=missing()}\n";
    let mut pool = InternPool::new();
    let (ast, parse_diags) = crate::parse::parse_source(src, &mut pool).expect("parser recovery");
    let mut sink = DiagSink::new();
    for diag in parse_diags {
        sink.emit(diag);
    }
    let uir = crate::astgen::generate(&ast, &mut pool, &mut sink);
    let mut context = CompilationContext::with_pool(pool);
    analyze(
        &uir,
        &mut sink,
        src,
        std::path::Path::new("<test>"),
        &mut context,
    );
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::ParseError);
    assert!(!any_code(&diags, DiagCode::UndefinedVariable));
    assert!(!any_code(&diags, DiagCode::UndefinedFunction));
}

#[test]
fn rejected_declaration_does_not_publish_its_binding() {
    let src = "fn main():\n\tx = obj.field{value=1}\n\tprint(x)\n";
    let mut pool = InternPool::new();
    let (ast, parse_diags) = crate::parse::parse_source(src, &mut pool).expect("parser recovery");
    let mut sink = DiagSink::new();
    for diag in parse_diags {
        sink.emit(diag);
    }
    let uir = crate::astgen::generate(&ast, &mut pool, &mut sink);
    let mut context = CompilationContext::with_pool(pool);
    analyze(
        &uir,
        &mut sink,
        src,
        std::path::Path::new("<test>"),
        &mut context,
    );
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 2, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::ParseError);
    assert_eq!(diags[1].code, DiagCode::UndefinedVariable);
    assert!(diags[1].message.contains("'x'"));
}

#[test]
fn lowercase_enum_construct_names_enum_and_points_at_constructor() {
    // `color.red(5)` treats a lowercase enum type as a method receiver.
    // The enum wording beats the misleading "undefined variable: 'color'"
    // and points at the PascalCase constructor spelling. A shadowing
    // variable still wins.
    let src = "enum color:\n\tred(v: int)\n\nfn main():\n\tc = color.red(5)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownEnum)
        .expect("UnknownEnum must fire");
    assert!(
        diag.message.contains("'color'") && diag.message.contains("enum"),
        "got {:?}",
        diag.message
    );
    let help = diag
        .notes
        .iter()
        .map(|n| n.message.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        help.contains("'Color'") && help.contains("'Color.red(...)'"),
        "got {:?}",
        help
    );
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn parenthesized_lowercase_enum_receiver_preserves_recovery() {
    let src = "enum color:\n\tred(v: int)\n\nfn main():\n\tc = (color).red(5)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownEnum)
        .expect("UnknownEnum must fire");
    let help = diag
        .notes
        .iter()
        .map(|note| note.message.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        help.contains("'Color'") && help.contains("'Color.red(...)'"),
        "got {:?}",
        help
    );
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
}

#[test]
fn tuple_variant_arity_words_by_position_not_synthesized_names() {
    // `Opt.Some()` / `Opt.Some(1, 2)`: the tuple payload's "0" field
    // name is synthesized — the messages count positional arguments
    // instead. Codes unchanged (E0120 / E0122).
    let src =
        "enum Opt:\n\tSome(int)\n\tNone\n\nfn main():\n\ta = Opt.Some()\n\tb = Opt.Some(1, 2)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let missing = diags
        .iter()
        .find(|d| d.code == DiagCode::MissingVariantFields)
        .expect("missing-fields diag must fire");
    assert_eq!(missing.message, "'Some' takes 1 positional argument; got 0");
    let extra = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownVariantField)
        .expect("extra-positional diag must fire");
    assert_eq!(
        extra.message,
        "found a second positional argument — 'Some' takes 1"
    );
}

#[test]
fn unit_variant_paren_construct_is_rejected() {
    // `Color.Red()` was silently accepted; the paren form is the
    // named/tuple construct shape misapplied (E0125).
    let src = "enum Color:\n\tRed\n\tGreen\n\nfn main():\n\tc = Color.Red()\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UnitVariantConstructed);
    assert_eq!(
        diags[0].message,
        "'Red' is a unit variant — construct it as Color.Red"
    );
}

#[test]
fn bare_variant_call_names_its_enums() {
    // `Some(1)`: the callee is a variant, not a function — name the
    // enum and show the construct spelling (still E0011). Some is a
    // tuple variant, so the example uses parens.
    let src = "enum Opt:\n\tSome(int)\n\tNone\n\nfn main():\n\tx = Some(1)\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UndefinedFunction);
    assert_eq!(
        diags[0].message,
        "'Some' is a variant of enum 'Opt' — construct it as Opt.Some(...)"
    );
}

#[test]
fn bare_named_variant_call_shows_brace_form() {
    // `Some(1)` against a named-payload variant: the example must use
    // the brace construction, not the paren form.
    let src = "enum Opt:\n\tSome(value: int)\n\tNone\n\nfn main():\n\tx = Some(1)\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UndefinedFunction);
    assert_eq!(
        diags[0].message,
        "'Some' is a variant of enum 'Opt' — construct it as Opt.Some{field=value}"
    );
}

#[test]
fn bare_unit_variant_call_shows_no_argument_list() {
    // `Red(1)` against a unit variant: neither parens nor braces —
    // the example is the bare spelling.
    let src = "enum Color:\n\tRed\n\tGreen\n\nfn main():\n\tc = Red(1)\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UndefinedFunction);
    assert_eq!(
        diags[0].message,
        "'Red' is a variant of enum 'Color' — construct it as Color.Red"
    );
}

#[test]
fn bare_variant_call_with_failed_enum_does_not_panic() {
    // `Circle(5.0)` where Shape failed to define (unknown payload
    // type): `enum_types` carries Shape error-typed, which used to
    // reach `enum_view` and trip its Enum-tag assert. The carrier
    // scan skips error types now, so the call falls back to the
    // plain undefined-function error.
    let src = "enum Shape:\n\tCircle(nosuchtype)\n\nfn main():\n\tCircle(5.0)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UndefinedFunction)
        .expect("undefined-function diag must surface");
    assert_eq!(diag.message, "undefined function: 'Circle'");
}

#[test]
fn struct_name_as_construct_receiver_names_the_brace_form() {
    // `Point.make(1.0)`: a struct name in enum-construct position —
    // structs construct with braces (E0041).
    let src = "struct Point:\n\tx: float\n\nfn main():\n\tp = Point.make(1.0)\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "exactly one error: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::NotAStruct);
    assert_eq!(
        diags[0].message,
        "'Point' is a struct, not an enum — construct it as Point{x=...}"
    );
}

#[test]
fn unknown_field_on_tuple_variant_hints_the_paren_form() {
    // `Opt.Some{v=1}`: the brace form on a tuple variant — the
    // unknown-field message appends the paren spelling.
    let src = "enum Opt:\n\tSome(int)\n\tNone\n\nfn main():\n\tx = Opt.Some{v=1}\n";
    let (_t, diags, _p) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|d| d.code == DiagCode::UnknownField)
        .expect("unknown-field diag must fire");
    assert_eq!(
        diag.message,
        "variant 'Some' of enum 'Opt' has no field 'v'; 'Some' is a tuple variant: Opt.Some(...)"
    );
}

#[test]
fn sema_resolves_variant_and_error_field_identities() {
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\nerror Named(code: int, message: str)\nerrors IoError:\n\tInvalid(code: int, message: str)\nfn main():\n\trect = Shape.Rectangle{height=2.0, width=1.0}\n\tnominal = Named(message=\"bad\", code=1)\n\tqualified = IoError.Invalid(message=\"bad\", code=1)\n";
    let (tirs, context) = run(src).expect("named fields should resolve in Sema");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");

    for (index, expected_ty) in ["Shape", "Named", "IoError.Invalid"]
        .into_iter()
        .enumerate()
    {
        let decl = main.var_decl_view(stmt_at(main, index));
        let view = main.enum_lit_view(decl.initializer);
        assert_eq!(pool.display(view.ty).to_string(), expected_ty);
        assert_eq!(view.variant_index, 0);
        let fields: Vec<_> = view.fields().collect();
        assert_eq!(
            fields.iter().map(|&(field, _)| field).collect::<Vec<_>>(),
            [0, 1],
            "{expected_ty} must use declaration-order fields"
        );
        match main.inst(fields[0].1).data {
            ryo_core::tir::TirData::Float(value) if index == 0 => assert_eq!(value, 1.0),
            ryo_core::tir::TirData::Int(value) if index != 0 => assert_eq!(value, 1),
            ref other => panic!("wrong first payload value for {expected_ty}: {other:?}"),
        }
        match main.inst(fields[1].1).data {
            ryo_core::tir::TirData::Float(value) if index == 0 => assert_eq!(value, 2.0),
            ryo_core::tir::TirData::Str(value) if index != 0 => {
                assert_eq!(pool.str(value), "bad")
            }
            ref other => panic!("wrong second payload value for {expected_ty}: {other:?}"),
        }
    }
}

#[test]
fn unknown_named_argument_preserves_expression_diagnostics() {
    let src = "enum Shape:\n\tRectangle(width: float, height: float)\nfn main():\n\trect = Shape.Rectangle{widht=missing, height=2.0}\n";
    let (tirs, diags, context) = run_with_errors(src);
    let pool = context.pool();
    assert_eq!(count_code(&diags, DiagCode::UnknownField), 1, "{diags:?}");
    assert_eq!(
        count_code(&diags, DiagCode::UndefinedVariable),
        1,
        "{diags:?}"
    );
    assert_eq!(
        count_code(&diags, DiagCode::MissingVariantFields),
        0,
        "{diags:?}"
    );
    assert_eq!(diags.len(), 2, "{diags:?}");

    let main = tir_named(&tirs, pool, "main");
    let decl = main.var_decl_view(stmt_at(main, 0));
    let fields: Vec<_> = main.enum_lit_view(decl.initializer).fields().collect();
    let width = fields
        .iter()
        .find(|&&(field, _)| field == 0)
        .expect("width recovery");
    assert_eq!(main.inst(width.1).tag, TirTag::Unreachable);
    assert!(matches!(
        main.inst(width.1).data,
        ryo_core::tir::TirData::None
    ));
    let height = fields
        .iter()
        .find(|&&(field, _)| field == 1)
        .expect("height value");
    assert!(matches!(
        main.inst(height.1).data,
        ryo_core::tir::TirData::Float(2.0)
    ));
}

#[test]
fn named_arg_in_parens_enum_flavor_message_is_targeted() {
    let input = "enum Shape:\n\tCircle(float)\n\tRectangle(width: float, height: float)\n\nfn main():\n\tprint(Shape.Circle(radius=5.0))\n";
    let (_tirs, diags, _pool) = run_with_errors(input);
    let errors = diags
        .iter()
        .filter(|diag| diag.severity == ryo_core::diag::Severity::Error)
        .collect::<Vec<_>>();
    assert_eq!(errors.len(), 1, "expected exactly one error: {diags:?}");
    assert_eq!(errors[0].code, DiagCode::NamedArgInParens);
    assert_eq!(
        errors[0].message,
        "unexpected '=' — 'Circle' takes positional arguments: \
         Shape.Circle(...); named fields use braces on named variants: \
         Shape.Variant{field=value}"
    );
    assert!(!errors[0].message.contains("expected '('"));
}

#[test]
fn unknown_variant_payload_diagnostics_still_surface() {
    let src = "enum Shape:\n\tCircle(float)\nfn main():\n\tvalue = Shape.Hexagon(missing)\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(count_code(&diags, DiagCode::UnknownVariant), 1, "{diags:?}");
    assert_eq!(
        count_code(&diags, DiagCode::UndefinedVariable),
        1,
        "{diags:?}"
    );
    assert_eq!(
        count_code(&diags, DiagCode::MissingVariantFields),
        0,
        "{diags:?}"
    );
    assert_eq!(diags.len(), 2, "{diags:?}");
}

#[test]
fn unknown_type_named_payload_diagnostics_still_surface() {
    let src = "fn main():\n\tvalue = Missing.Create{value=missing}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(count_code(&diags, DiagCode::UnknownType), 1, "{diags:?}");
    assert_eq!(
        count_code(&diags, DiagCode::UndefinedVariable),
        1,
        "{diags:?}"
    );
    assert_eq!(diags.len(), 2, "{diags:?}");
}

#[test]
fn mixed_variant_fields_analyze_recovery_arguments_once() {
    let src =
        "enum Shape:\n\tCircle(float)\nfn main():\n\tvalue = Shape.Circle(1, radius=missing)\n";
    let mut pool = InternPool::new();
    let (ast, parse_diags) = crate::parse::parse_source(src, &mut pool).expect("parse recovers");
    let mut sink = DiagSink::new();
    for diag in parse_diags {
        sink.emit(diag);
    }
    let uir = crate::astgen::generate(&ast, &mut pool, &mut sink);
    let mut context = CompilationContext::new();
    let _ = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        src,
        std::path::Path::new("<test>"),
        &mut context,
    );
    let diags = sink.into_diags();
    assert_eq!(count_code(&diags, DiagCode::ParseError), 1, "{diags:?}");
    assert_eq!(
        count_code(&diags, DiagCode::UndefinedVariable),
        1,
        "{diags:?}"
    );
    assert_eq!(diags.len(), 2, "{diags:?}");
}

#[test]
fn sema_defines_forward_and_cross_kind_nominals() {
    let src = "struct Holder:\n\tvalue: LaterEnum\n\nenum LaterEnum:\n\tEmpty\n\nerror LaterError(holder: Holder, encoding: Utf8Error)\n\nfn recurse(n: int) -> LaterEnum:\n\tif n == 0:\n\t\treturn LaterEnum.Empty\n\treturn recurse(n - 1)\n\nfn main():\n\tvalue = LaterError(holder=Holder{value=recurse(1)}, encoding=Utf8Error(\"bad\"))\n";
    let (tirs, context) = run(src).expect("forward nominal shells and explicit recursion resolve");
    let pool = context.pool();
    let recurse = tir_named(&tirs, pool, "recurse");
    assert_eq!(pool.display(recurse.return_type).to_string(), "LaterEnum");
    let main = tir_named(&tirs, pool, "main");
    let value = main.var_decl_view(stmt_at(main, 0)).initializer;
    assert_eq!(pool.display(main.inst(value).ty).to_string(), "LaterError");
    assert!(
        pool.enum_view(main.inst(value).ty)
            .variants()
            .next()
            .is_some()
    );
}

#[test]
fn duplicate_enum_payload_field_fails_declaration_before_layout() {
    let (_tirs, diags, _pool) = run_with_errors(
        "enum Shape:\n\tRectangle(width: int, width: str)\n\tCircle(int)\nfn main():\n\treturn\n",
    );
    assert_eq!(
        count_code(&diags, DiagCode::DuplicateStructField),
        1,
        "{diags:?}"
    );
}

#[test]
fn duplicate_enum_payload_is_not_repeated_after_dependency_resolution() {
    let (_tirs, diags, _pool) = run_with_errors(
        "enum Shape:\n\tBad(x: int, x: str)\n\tGood(Later)\nenum Later:\n\tValue\nfn main():\n\treturn\n",
    );
    assert_eq!(
        count_code(&diags, DiagCode::DuplicateStructField),
        1,
        "{diags:?}"
    );
}

#[test]
fn failed_enum_equality_recovers_without_layout() {
    let (_tirs, diags, _pool) = run_with_errors(
        "enum Bad:\n\tCase(Missing)\nfn equal(a: Bad, b: Bad) -> bool:\n\treturn a == b\nfn main():\n\treturn\n",
    );
    assert_eq!(count_code(&diags, DiagCode::UnknownType), 1, "{diags:?}");
}

#[test]
fn enum_payload_field_names_are_scoped_per_variant() {
    let src = "enum Choice:\n\tFirst(value: int)\n\tSecond(value: int)\nfn main():\n\tresult = Choice.First{value=1}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(diags.is_empty(), "{diags:?}");
}
