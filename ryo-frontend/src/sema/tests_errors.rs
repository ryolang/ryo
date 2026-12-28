use super::tests::*;
use super::*;
use crate::astgen;
use ryo_core::ast;
use ryo_core::tir::{TirData, TirTag};
use ryo_core::types::TypeKind;

#[test]
fn explicit_and_inferred_error_union_signatures_resolve() {
    let src = "error A\nerror B\n\
               fn one() -> A!str:\n\tpanic(\"x\")\n\
               fn many() -> (B | A | A)!str:\n\tpanic(\"x\")\n\
               fn inferred() -> !str:\n\tpanic(\"x\")\n\
               fn void_success() -> A!void:\n\tpanic(\"x\")\n";
    let (tirs, context) = run(src).expect("error union signatures should resolve");
    let pool = context.pool();

    let one = tir_named(&tirs, pool, "one").return_type;
    let many = tir_named(&tirs, pool, "many").return_type;
    let inferred = tir_named(&tirs, pool, "inferred").return_type;
    let void_success = tir_named(&tirs, pool, "void_success").return_type;
    assert_eq!(pool.display(one).to_string(), "A!str");
    assert_eq!(pool.display(many).to_string(), "(A | B)!str");
    assert_eq!(pool.display(inferred).to_string(), "!str");
    assert_eq!(pool.display(void_success).to_string(), "A!void");
    assert_eq!(pool.kind(one), TypeKind::ErrorUnion);
    assert_eq!(pool.kind(many), TypeKind::ErrorUnion);
    assert_eq!(pool.kind(inferred), TypeKind::ErrorUnion);
    assert_eq!(pool.error_union_view(void_success).success, pool.void());
}

#[test]
fn later_declared_error_resolves_with_owned_payload() {
    let src = "fn f() -> Later!void:\n\tpanic(\"x\")\n\
               error Later(str)\n";
    let (tirs, context) = run(src).expect("later error declaration should resolve");
    let pool = context.pool();
    let return_type = tir_named(&tirs, pool, "f").return_type;
    let error_set = pool.error_union_view(return_type).error_set;
    assert_eq!(pool.kind(error_set), TypeKind::DeclaredError);
    assert_eq!(pool.display(error_set).to_string(), "Later");
    let variant = pool.enum_view(error_set).variants().next().unwrap();
    assert_eq!(variant.fields.len(), 1);
    assert_eq!(variant.fields[0].ty, pool.str_());
}

#[test]
fn explicit_error_unions_are_valid_owned_annotations() {
    let src = "error E\n\
               struct Holder:\n\tvalue: E!int\n\
               fn take(value: E!int):\n\treturn\n";
    run(src).expect("explicit unions should be valid parameter and field types");
}

#[test]
fn failed_error_union_field_coercion_recovers_with_unreachable() {
    let named =
        "error E\nstruct Holder:\n\tvalue: E!int\nfn main():\n\tvalue = Holder{value=true}\n";
    let anonymous =
        "error E\nfn take(value: {value: E!int}):\n\treturn\nfn main():\n\ttake({value=true})\n";
    let independent = "error E\nfn take(value: {result: E!int, count: int}):\n\treturn\nfn main():\n\ttake({result=true, count=false})\n";

    for (src, expected_diagnostics) in [(named, 1), (anonymous, 1), (independent, 2)] {
        let (tirs, diags, context) = run_with_errors(src);
        let pool = context.pool();
        assert_eq!(
            count_code(&diags, DiagCode::TypeMismatch),
            expected_diagnostics,
            "{diags:?}"
        );
        assert_eq!(
            diags.len(),
            expected_diagnostics,
            "unexpected diagnostics: {diags:?}"
        );
        assert!(tirs.iter().any(|tir| {
            tir.instructions
                .iter()
                .skip(1)
                .any(|inst| inst.tag == TirTag::Unreachable && inst.ty == pool.error_type())
        }));
        crate::pipeline::BuiltProgram::build(tirs, pool)
            .analysis_ready(pool)
            .expect("diagnosed field coercions must leave inspectable artifacts");
    }
}

#[test]
fn duplicate_error_declaration_is_rejected() {
    let (_tirs, diags, _pool) = run_with_errors("error A\nerror A\n");
    assert_eq!(count_code(&diags, DiagCode::DuplicateDeclaration), 1);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
}

#[test]
fn error_names_collide_with_struct_and_enum_names() {
    let cases = [
        "error A\nstruct A:\n\tvalue: int\n",
        "struct A:\n\tvalue: int\nerror A\n",
        "error A\nenum A:\n\tV\n",
        "enum A:\n\tV\nerror A\n",
    ];
    for src in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert_eq!(
            count_code(&diags, DiagCode::DuplicateDeclaration),
            1,
            "{src:?}: {diags:?}"
        );
        assert_eq!(diags.len(), 1, "{src:?}: {diags:?}");
    }
}

#[test]
fn view_typed_error_payload_is_rejected() {
    for src in ["error E(strview)\n", "error E(value: bytesview)\n"] {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert!(
            any_code(&diags, DiagCode::ViewFieldType),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn infinite_by_value_error_payload_is_rejected() {
    let cases = [
        "error Loop(Loop)\n",
        "error A(B)\nerror B(A)\n",
        "error A(S)\nstruct S:\n\ta: A\n",
    ];
    for src in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert!(
            any_code(&diags, DiagCode::InfiniteSize),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn duplicate_error_payload_field_is_rejected() {
    let (_tirs, diags, _pool) = run_with_errors("error Duplicate(field: int, field: str)\n");
    assert!(any_code(&diags, DiagCode::DuplicateStructField));
}

#[test]
fn invalid_error_union_success_types_are_rejected() {
    let cases = [
        "error E\nfn f() -> E!never:\n\tpanic(\"x\")\n",
        "error E\nfn f() -> E!strview:\n\tpanic(\"x\")\n",
        "error E\nfn f() -> E!bytesview:\n\tpanic(\"x\")\n",
        "error E\nfn f() -> E!E:\n\tpanic(\"x\")\n",
        "error E\nerror F\nfn f() -> E!F!int:\n\tpanic(\"x\")\n",
    ];
    for src in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert!(
            any_code(&diags, DiagCode::TypeMismatch),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn inferred_error_union_is_rejected_outside_function_return_position() {
    let cases = [
        "fn f(value: !int):\n\treturn\n",
        "error E(!int)\n",
        "struct S:\n\tvalue: !int\n",
        "fn main():\n\tvalue: !int = 1\n",
    ];
    for src in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert!(
            diags.iter().any(|d| d.code == DiagCode::TypeMismatch
                && d.message.contains("function-return position")),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn explicit_empty_error_set_is_rejected_during_sema() {
    let mut pool = InternPool::new();
    let function_name = pool.intern_str("f");
    let int_name = pool.intern_str("int");
    let mut ast = ast::Ast::new();
    let int = ast::TypeExpr::new(int_name, Span::EMPTY);
    let return_type = ast.error_union_type(&[], int, false, Span::EMPTY);
    let body = ast.return_stmt(None, Span::EMPTY);
    let function = ast.function_def(
        ast::Ident::new(function_name, Span::EMPTY),
        &[],
        Some(return_type),
        &[body],
        Span::EMPTY,
    );
    ast.set_top_level(vec![function]);

    let mut sink = DiagSink::new();
    let uir = astgen::generate(&ast, &mut pool, &mut sink);
    assert!(!sink.has_errors(), "AstGen preserves the invalid union");
    let mut context = CompilationContext::new();
    let _ = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        "",
        std::path::Path::new("<test>"),
        &mut context,
    );
    let diags = sink.into_diags();
    assert!(any_code(&diags, DiagCode::TypeMismatch));
    assert!(diags[0].message.contains("at least one error"));
}

#[test]
fn error_union_member_must_be_a_declared_error() {
    let src = "struct S:\n\tvalue: int\nfn f() -> S!int:\n\tpanic(\"x\")\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(any_code(&diags, DiagCode::TypeMismatch));
}

#[test]
fn unit_positional_and_named_errors_construct_enum_literals() {
    let src = "error Unit\nerror Positional(int, str)\nerror Named(status: int, message: str)\n\
               fn main():\n\tu = Unit\n\tp = Positional(7, \"seven\")\n\tn = Named(message=\"seven\", status=7)\n";
    let (tirs, context) = run(src).expect("declared errors should construct");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let literals: Vec<_> = main
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, inst)| inst.tag == TirTag::EnumLit)
        .map(|(index, inst)| (TirRef::from_raw(index as u32), inst))
        .collect();
    assert_eq!(literals.len(), 3, "unexpected TIR: {main:?}");
    assert!(literals.iter().all(|(_, inst)| {
        pool.kind(inst.ty) == TypeKind::DeclaredError
            && pool.enum_view(inst.ty).variants().count() == 1
    }));
    let fields: Vec<_> = main
        .enum_lit_view(literals[2].0)
        .fields()
        .map(|(index, _)| index)
        .collect();
    assert_eq!(fields, vec![0, 1], "named fields use declaration order");
}

#[test]
fn error_constructor_shape_and_payload_errors_are_diagnosed() {
    let cases = [
        (
            "error E(int)\nfn main():\n\tx = E()\n",
            DiagCode::MissingVariantFields,
        ),
        (
            "error E(int)\nfn main():\n\tx = E(1, 2)\n",
            DiagCode::UnknownVariantField,
        ),
        (
            "error E(value: int)\nfn main():\n\tx = E(other=1)\n",
            DiagCode::UnknownVariantField,
        ),
        (
            "error E(value: int)\nfn main():\n\tx = E(value=1, value=2)\n",
            DiagCode::DuplicateVariantField,
        ),
        (
            "error E(a: int, b: str)\nfn main():\n\tx = E(a=1)\n",
            DiagCode::MissingVariantFields,
        ),
        (
            "error E(int)\nfn main():\n\tx = E(\"bad\")\n",
            DiagCode::TypeMismatch,
        ),
        (
            "error E(value: int)\nfn main():\n\tx = E(value=\"bad\")\n",
            DiagCode::TypeMismatch,
        ),
    ];
    for (src, code) in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert!(any_code(&diags, code), "{src:?}: {diags:?}");
        assert!(
            !any_code(&diags, DiagCode::UndefinedFunction),
            "{src:?}: {diags:?}"
        );
        assert!(
            !any_code(&diags, DiagCode::UndefinedVariable),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn ordinary_calls_reject_named_arguments() {
    let src = "fn Work(value: int) -> int:\n\treturn value\n\
               fn main():\n\tresult = Work(value=1)\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(
        diags.iter().any(|diag| {
            diag.code == DiagCode::NamedArgInParens || diag.message.contains("named arguments")
        }),
        "unexpected diagnostics: {diags:?}"
    );
}

#[test]
fn rejected_return_assert_recovers_with_unreachable() {
    for (name, src) in [
        ("main", "fn main():\n\treturn assert(true, \"ok\")\n"),
        (
            "check",
            "error E\nfn check() -> E!int:\n\treturn assert(true, \"ok\")\n",
        ),
    ] {
        let (tirs, diags, context) = run_with_errors(src);
        let pool = context.pool();
        assert_eq!(count_code(&diags, DiagCode::TypeMismatch), 1, "{diags:?}");
        assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
        let main = tir_named(&tirs, pool, name);
        let root = stmt_at(main, 0);
        let TirData::UnOp(operand) = main.inst(root).data else {
            panic!("return must have an operand")
        };
        assert_eq!(main.inst(operand).tag, TirTag::Unreachable);
        assert_eq!(main.inst(operand).ty, pool.error_type());
        crate::pipeline::BuiltProgram::build(tirs, pool)
            .analysis_ready(pool)
            .expect("rejected return expressions must leave inspectable artifacts");
    }
}

#[test]
fn borrowed_error_union_alias_forwarding_preserves_ownership() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn take(value: (IoError.Eof | IoError.ReadFailed)!str):\n\treturn\nfn forward(value: IoError!str):\n\ttake(value)\nfn main():\n\tforward(IoError.Eof)\n";
    let (tirs, context) = run(src).expect("equivalent union spellings should type-check");
    let pool = context.pool();
    let forward = tir_named(&tirs, pool, "forward");
    assert!(
        forward
            .instructions
            .iter()
            .skip(1)
            .any(|inst| { inst.tag == TirTag::ErrorUnionCoerce })
    );
    let mut sink = DiagSink::new();
    crate::pipeline::BuiltProgram::build(tirs, pool)
        .analyze(pool, &mut sink)
        .expect("equivalent union spellings must preserve borrowed parameters");
    assert!(!sink.has_errors(), "{sink:?}");
}

#[test]
fn coerced_borrow_and_move_share_source_owner() {
    let declarations =
        "errors G:\n\tB(str)\nfn check(borrowed: G!int, move moved: G.B!int):\n\treturn\n";
    for (main, expected) in [
        (
            "fn main():\n\tx: G.B!int = G.B(\"heap\")\n\tcheck(x, x)\n",
            1,
        ),
        (
            "fn main():\n\tx: G.B!int = G.B(\"x\")\n\ty: G.B!int = G.B(\"y\")\n\tcheck(x, y)\n",
            0,
        ),
    ] {
        let src = format!("{declarations}{main}");
        let (tirs, context) = run(&src).expect("call should type-check");
        let pool = context.pool();
        let main_tir = tir_named(&tirs, pool, "main").clone();
        assert!(
            main_tir
                .instructions
                .iter()
                .skip(1)
                .any(|inst| inst.tag == TirTag::ErrorUnionCoerce)
        );
        let mut sink = DiagSink::new();
        let analyzed = crate::pipeline::BuiltProgram::build(tirs, pool)
            .analyze(pool, &mut sink)
            .expect("ownership analysis should complete");
        let flow = analyzed
            .tirs()
            .iter()
            .zip(analyzed.flows())
            .find(|(tir, _)| tir.decl == main_tir.decl)
            .map(|(_, flow)| flow)
            .expect("main Flow");
        for (index, inst) in main_tir.instructions.iter().enumerate().skip(1) {
            if inst.tag != TirTag::ErrorUnionCoerce {
                continue;
            }
            let r = ryo_core::tir::TirRef::from_raw(index as u32);
            for site in flow.uses_of(ryo_core::flow::ValueId::from_tir(r)) {
                let parent = site.user.source();
                if main_tir.inst(parent).tag != TirTag::Call {
                    continue;
                }
                let ryo_core::flow::UseKind::Operand { index } = site.kind else {
                    continue;
                };
                let call = main_tir.call_view(parent);
                let arg_index = index as usize;
                if call.args.get(arg_index) != Some(r) {
                    continue;
                }
                let mode = call
                    .modes
                    .get(arg_index)
                    .unwrap_or(ryo_core::tir::ParamMode::Borrow);
                let TirData::UnOp(operand) = inst.data else {
                    unreachable!()
                };
                if mode == ryo_core::tir::ParamMode::Borrow {
                    assert!(
                        pool.compatible(inst.ty, main_tir.instructions[operand.index()].ty),
                        "borrow argument has incompatible coercion: {} to {}",
                        pool.display(main_tir.instructions[operand.index()].ty),
                        pool.display(inst.ty)
                    );
                }
            }
        }
        let has_errors = sink.has_errors();
        let diags = sink.into_diags();
        if expected == 0 {
            assert!(!has_errors, "{diags:?}");
        } else {
            assert_eq!(
                count_code(&diags, DiagCode::MoveWhileBorrowedInCall),
                expected,
                "{diags:?}"
            );
        }
    }
}

#[test]
fn returns_and_typed_bindings_wrap_success_and_error_values() {
    let src = "error A\nerror B\n\
               fn success() -> (A | B)!int:\n\treturn 7\n\
               fn failure() -> (A | B)!int:\n\treturn A\n\
               fn locals() -> A!int:\n\tvalue: A!int = 1\n\terr: A!int = A\n\treturn value\n";
    let (tirs, context) = run(src).expect("union coercions should succeed");
    let pool = context.pool();
    for name in ["success", "failure"] {
        let tir = tir_named(&tirs, pool, name);
        let ret = stmt_at(tir, 0);
        let TirData::UnOp(operand) = tir.inst(ret).data else {
            panic!("return must have an operand")
        };
        assert_eq!(tir.inst(operand).tag, TirTag::ErrorUnionCoerce, "{name}");
        assert_eq!(tir.inst(operand).ty, tir.return_type);
    }
    let locals = tir_named(&tirs, pool, "locals");
    for index in 0..2 {
        let decl = locals.var_decl_view(stmt_at(locals, index));
        assert_eq!(locals.inst(decl.initializer).tag, TirTag::ErrorUnionCoerce);
        assert_eq!(locals.inst(decl.initializer).ty, locals.return_type);
    }
}

#[test]
fn reassignment_coerces_success_error_and_narrower_union() {
    let src = "error A\nerror B\n\
               fn main():\n\tmut x: (A | B)!int = 1\n\tx = 2\n\tx = A\n\tmut narrow: A!int = 3\n\tx = narrow\n";
    let (tirs, context) = run(src).expect("union reassignment should coerce");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    for index in [1, 2, 4] {
        let value = main.assign_view(stmt_at(main, index)).value;
        assert_eq!(main.inst(value).tag, TirTag::ErrorUnionCoerce);
        assert_eq!(main.inst(value).ty, main.inst(stmt_at(main, index)).ty);
    }
}

#[test]
fn field_assignment_coerces_success_error_and_narrower_union() {
    let src = "error A\nerror B\nstruct Holder:\n\tvalue: (A | B)!int\n\
               fn wide() -> (A | B)!int:\n\treturn 0\n\
               fn narrow() -> A!int:\n\treturn 3\n\
               fn main():\n\tmut h = Holder{value=wide()}\n\th.value = 2\n\th.value = A\n\th.value = narrow()\n";
    let (tirs, context) = run(src).expect("union field assignment should coerce");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    for index in 1..=3 {
        let value = main.field_assign_view(stmt_at(main, index)).value;
        assert_eq!(main.inst(value).tag, TirTag::ErrorUnionCoerce);
        assert_eq!(main.inst(value).ty, main.inst(stmt_at(main, index)).ty);
    }
}

#[test]
fn call_arguments_coerce_success_error_set_and_narrower_union() {
    let src = "error A\nerror B\n\
               fn take(value: (A | B)!int) -> int:\n\treturn 0\n\
               fn narrow() -> A!int:\n\treturn 3\n\
               fn wide() -> (A | B)!int:\n\treturn B\n\
               fn from_set() -> int:\n\treturn wide() catch as err:\n\t\t_: take(err)\n\
               fn main():\n\ttake(1)\n\ttake(A)\n\ttake(narrow())\n";
    let (tirs, context) = run(src).expect("union call arguments should coerce");
    let pool = context.pool();
    let take = pool.find_str("take").expect("take is interned");
    let calls: Vec<_> = tirs
        .iter()
        .flat_map(|tir| {
            (1..tir.instructions.len() as u32)
                .map(TirRef::from_raw)
                .filter(|&r| tir.inst(r).tag == TirTag::Call && tir.call_view(r).name == take)
                .map(move |r| (tir, r))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(calls.len(), 4);
    for (tir, call) in calls {
        let arg = tir.call_view(call).args.at(0);
        assert_eq!(tir.inst(arg).tag, TirTag::ErrorUnionCoerce);
        assert_eq!(pool.kind(tir.inst(arg).ty), TypeKind::ErrorUnion);
    }
}

#[test]
fn narrower_unions_widen_but_narrowing_is_rejected() {
    let src = "error A\nerror B\n\
               fn narrow() -> A!int:\n\treturn 1\n\
               fn wide() -> (A | B)!int:\n\tvalue = narrow()\n\treturn value\n";
    let (tirs, context) = run(src).expect("subset union should widen");
    let pool = context.pool();
    let wide = tir_named(&tirs, pool, "wide");
    let ret = stmt_at(wide, 1);
    let TirData::UnOp(operand) = wide.inst(ret).data else {
        panic!("return must have an operand")
    };
    assert_eq!(wide.inst(operand).tag, TirTag::ErrorUnionCoerce);
    assert_eq!(wide.inst(operand).ty, wide.return_type);

    let bad = "error A\nerror B\n\
               fn wide() -> (A | B)!int:\n\treturn 1\n\
               fn narrow() -> A!int:\n\tvalue = wide()\n\treturn value\n";
    let (_tirs, diags, _pool) = run_with_errors(bad);
    assert!(any_code(&diags, DiagCode::TypeMismatch), "{diags:?}");
}

#[test]
fn incompatible_success_and_nonmember_errors_are_rejected() {
    let cases = [
        "error A\nfn f() -> A!int:\n\treturn \"bad\"\n",
        "error A\nerror B\nfn f() -> A!int:\n\treturn B\n",
        "error A\nerror B\nfn f() -> A!int:\n\tvalue: B!int = 1\n\treturn value\n",
    ];
    for src in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert!(
            any_code(&diags, DiagCode::TypeMismatch),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn unannotated_raw_union_bindings_remain_unions() {
    let src = "error A\nfn fail() -> A!int:\n\treturn A\nfn main():\n\tresult = fail()\n";
    let (tirs, context) = run(src).expect("raw inferred union binding should succeed");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let decl = stmt_at(main, 0);
    assert_eq!(pool.kind(main.inst(decl).ty), TypeKind::ErrorUnion);
    let init = main.var_decl_view(decl).initializer;
    assert_eq!(main.inst(init).ty, main.inst(decl).ty);
}

#[test]
fn value_bindings_shadow_error_constructors() {
    let src = "error E\n\
               fn param(E: int) -> int:\n\treturn E\n\
               fn main():\n\tE = 7\n\tvalue = E\n\tother = param(E)\n";
    let (tirs, context) = run(src).expect("bound values should win over error names");
    let pool = context.pool();
    let param = tir_named(&tirs, pool, "param");
    let ret = stmt_at(param, 0);
    let TirData::UnOp(operand) = param.inst(ret).data else {
        panic!("return must have an operand")
    };
    assert_eq!(param.inst(operand).tag, TirTag::Var);
    assert_eq!(param.inst(operand).ty, pool.int());
    let main = tir_named(&tirs, pool, "main");
    let value_init = main.var_decl_view(stmt_at(main, 1)).initializer;
    assert_eq!(main.inst(value_init).tag, TirTag::Var);
    assert_eq!(main.inst(value_init).ty, pool.int());
}

#[test]
fn direct_error_union_use_is_rejected_with_unwrap_guidance() {
    let bodies = [
        "result = fail()\n\tprint(result.0)\n",
        "result = fail()\n\tprint(result + 1)\n",
        "result = fail()\n\tif result:\n\t\tprint(1)\n",
        "result = fail()\n\tprint(result)\n",
        "result = fail()\n\tresult.len()\n",
        "result = fail()\n\tmatch result:\n\t\t_: 0\n",
    ];
    for body in bodies {
        let src = format!("error A\nfn fail() -> A!int:\n\treturn A\nfn main():\n\t{body}");
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert!(
            diags.iter().any(|diag| {
                diag.message.contains("try")
                    || diag.message.contains("catch")
                    || diag
                        .notes
                        .iter()
                        .any(|note| note.message.contains("try") || note.message.contains("catch"))
            }),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn direct_union_message_suggests_catching_and_binding_the_error() {
    let src = "error Timeout\nfn fail() -> Timeout!int:\n\treturn Timeout\n\
               fn main():\n\tresult = fail()\n\tprint(result.message())\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|diag| diag.message.contains("cannot call a method"))
        .expect("direct union message must be rejected");
    assert_eq!(
        diag.message,
        "cannot call a method on error union 'Timeout!int' directly"
    );
    assert_eq!(diag.notes.len(), 1, "{diag:?}");
    assert_eq!(
        diag.notes[0].message,
        "help: use an indented `catch as err:` handler that calls `err.message()` to catch and bind the error"
    );
}

#[test]
fn void_success_return_wraps_ok() {
    let src = "error A\nfn succeed() -> A!void:\n\treturn\n";
    let (tirs, context) = run(src).expect("void success should wrap in Ok");
    let pool = context.pool();
    let tir = tir_named(&tirs, pool, "succeed");
    let ret = stmt_at(tir, 0);
    assert_eq!(tir.inst(ret).tag, TirTag::Return);
    let TirData::UnOp(operand) = tir.inst(ret).data else {
        panic!("return must have an operand")
    };
    assert_eq!(tir.inst(operand).tag, TirTag::ErrorUnionCoerce);
    assert_eq!(tir.inst(operand).ty, tir.return_type);
}

#[test]
fn try_unwraps_success_and_early_returns_through_destination_coercion() {
    let src = r#"error A
error B
fn inner() -> A!str:
	return "ok"
fn outer() -> (A | B)!str:
	value = try inner()
	return value
"#;
    let (tirs, context) = run(src).expect("subset propagation should succeed");
    let pool = context.pool();
    let outer = tir_named(&tirs, pool, "outer");
    assert_eq!(
        outer
            .instructions
            .iter()
            .filter(|inst| inst.tag == TirTag::Call)
            .count(),
        1,
        "the try operand must be evaluated once"
    );
    let init = outer.var_decl_view(stmt_at(outer, 0)).initializer;
    assert_eq!(outer.inst(init).tag, TirTag::Match);
    assert_eq!(outer.inst(init).ty, pool.str_());
    let view = outer.match_view(init);
    let arms: Vec<_> = view.arms().collect();
    assert_eq!(arms.len(), 2);
    let ryo_core::tir::MatchBodyView::Expr(_) = arms[0].body else {
        panic!("Ok must yield the extracted success value")
    };
    let err_stmts: Vec<_> = arms[1].body.stmts().collect();
    assert_eq!(err_stmts.len(), 1);
    assert_eq!(outer.inst(err_stmts[0]).tag, TirTag::Return);
    let TirData::UnOp(coercion) = outer.inst(err_stmts[0]).data else {
        panic!("the error arm must return the coerced error")
    };
    assert_eq!(outer.inst(coercion).tag, TirTag::ErrorUnionCoerce);
    assert_eq!(outer.inst(coercion).ty, outer.return_type);
    let TirData::UnOp(error) = outer.inst(coercion).data else {
        panic!("union coercion must consume the active error")
    };
    assert_eq!(pool.kind(outer.inst(error).ty), TypeKind::DeclaredError);
}

#[test]
fn generated_try_and_catch_bindings_receive_ids() {
    let src = r#"error A
fn inner() -> A!int:
	return 1
fn try_outer() -> A!int:
	value = try inner()
	return value
fn catch_main():
	value = inner() catch:
		A: 0
	print(value)
"#;
    let (tirs, context) = run(src).expect("direct try and catch should compile");
    let pool = context.pool();
    let mut generated = Vec::new();
    for (function, prefix) in [("try_outer", "__ryo_try_"), ("catch_main", "__ryo_catch_")] {
        let tir = tir_named(&tirs, pool, function);
        for index in 1..tir.instructions.len() {
            let reference = TirRef::from_raw(index as u32);
            if tir.inst(reference).tag != TirTag::Match {
                continue;
            }
            for binding in tir
                .match_view(reference)
                .arms()
                .flat_map(|arm| arm.bindings())
            {
                let info = tir
                    .bindings()
                    .get(binding.id)
                    .expect("generated binding metadata");
                let name = pool.str(info.name);
                if name.starts_with(prefix) {
                    generated.push((name.to_string(), binding.id, info.scope));
                }
            }
        }
    }
    assert_eq!(generated.len(), 4, "generated bindings: {generated:?}");
    for prefix in [
        "__ryo_try_success_",
        "__ryo_try_error_",
        "__ryo_catch_success_",
        "__ryo_catch_error_",
    ] {
        assert_eq!(
            generated
                .iter()
                .filter(|(name, _, _)| name.starts_with(prefix))
                .count(),
            1,
            "missing generated binding for {prefix}"
        );
    }
    for prefix in ["__ryo_try_", "__ryo_catch_"] {
        let ids = generated
            .iter()
            .filter(|(name, _, _)| name.starts_with(prefix))
            .map(|(_, id, _)| *id)
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "IDs must differ within {prefix} scope");
    }
}

#[test]
fn try_rejects_a_non_union_operand() {
    let src = r#"error A
fn f() -> A!int:
	value = try 1
	return value
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostic cascade: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(
        diags[0].message.contains("try") && diags[0].message.contains("error union operand"),
        "{diags:?}"
    );
}

#[test]
fn try_rejects_void_and_non_union_enclosing_returns() {
    let cases = [
        r#"error A
fn inner() -> A!int:
	return 1
fn main():
	value = try inner()
"#,
        r#"error A
fn inner() -> A!int:
	return 1
fn f() -> int:
	value = try inner()
	return value
"#,
    ];
    for src in cases {
        let (_tirs, diags, _pool) = run_with_errors(src);
        assert_eq!(diags.len(), 1, "{src:?}: {diags:?}");
        assert_eq!(diags[0].code, DiagCode::TypeMismatch);
        assert!(
            diags[0].message.contains("try")
                && diags[0].message.contains("enclosing function")
                && diags[0].message.contains("error union"),
            "{src:?}: {diags:?}"
        );
    }
}

#[test]
fn try_lists_every_missing_destination_error_in_order() {
    let src = r#"error A
error B
error C
fn inner() -> (A | B | C)!int:
	return 1
fn outer() -> A!int:
	value = try inner()
	return value
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostic cascade: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(
        diags[0].message.contains("missing error members 'B', 'C'"),
        "{diags:?}"
    );
}

#[test]
fn try_rejects_nominal_error_conversion() {
    let src = r#"error A
error B
fn inner() -> B!int:
	return 1
fn outer() -> A!int:
	value = try inner()
	return value
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostic cascade: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(
        diags[0].message.contains("missing error member 'B'"),
        "{diags:?}"
    );
}

#[test]
fn bare_try_statement_accepts_void_success() {
    let src = r#"error A
fn inner() -> A!void:
	return
fn outer() -> A!void:
	try inner()
	return
"#;
    let (tirs, context) = run(src).expect("a bare try statement should allow void success");
    let pool = context.pool();
    let outer = tir_named(&tirs, pool, "outer");
    let stmt = stmt_at(outer, 0);
    assert_eq!(outer.inst(stmt).tag, TirTag::ExprStmt);
    let TirData::UnOp(init) = outer.inst(stmt).data else {
        panic!("expression statement must wrap try")
    };
    assert_eq!(outer.inst(init).tag, TirTag::Match);
    assert_eq!(outer.inst(init).ty, pool.void());
}

#[test]
fn catch_forms_return_the_operand_success_type() {
    let direct = r#"error NotFound
fn find() -> NotFound!str:
	return NotFound
fn main():
	value = find() catch as err:
		NotFound: "unknown"
	print(value)
"#;
    let bare = direct.replace("catch as err", "catch");
    let nested = r#"error NotFound
fn find() -> NotFound!str:
	return NotFound
fn main():
	value = find() catch as err:
		match err:
			NotFound: "unknown"
	print(value)
"#;

    for src in [direct, &bare, nested] {
        let (tirs, context) = run(src).expect("catch should return its success type");
        let pool = context.pool();
        let main = tir_named(&tirs, pool, "main");
        let init = main.var_decl_view(stmt_at(main, 0)).initializer;
        assert_eq!(main.inst(init).tag, TirTag::Match, "{src}");
        assert_eq!(main.inst(init).ty, pool.str_(), "{src}");
    }
}

#[test]
fn catch_rejects_non_exhaustive_direct_arms() {
    let src = r#"error A
error B
fn find() -> (A | B)!int:
	return A
fn main():
	value = find() catch:
		A: 1
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(any_code(&diags, DiagCode::NonExhaustiveMatch), "{diags:?}");
}

#[test]
fn catch_rejects_handler_type_mismatch() {
    let src = r#"error A
fn find() -> A!int:
	return A
fn main():
	value = find() catch as err:
		"bad"
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(any_code(&diags, DiagCode::ArmTypeMismatch), "{diags:?}");
}

#[test]
fn catch_requires_an_error_union_operand() {
    let src = r#"fn main():
	value = 1 catch as err:
		_: 0
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostic cascade: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch, "{diags:?}");
    assert!(
        diags[0].message.contains("catch") && diags[0].message.contains("error union"),
        "{diags:?}"
    );
}

#[test]
fn catch_allows_a_diverging_handler() {
    let src = r#"error A
fn find() -> A!int:
	return 7
fn main():
	value = find() catch as err:
		panic("failure")
	print(value)
"#;
    let (tirs, context) = run(src).expect("a diverging handler should join with Ok(int)");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let init = main.var_decl_view(stmt_at(main, 0)).initializer;
    assert_eq!(main.inst(init).tag, TirTag::Match);
    assert_eq!(main.inst(init).ty, pool.int());
}

#[test]
fn catch_warns_once_at_an_unused_shared_binding() {
    let src = r#"error A(str)
fn find() -> A!int:
	return A("failure")
fn main():
	value = find() catch as err:
		A(_): 0
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    let warnings: Vec<_> = diags
        .iter()
        .filter(|diag| diag.code == DiagCode::DeadStore)
        .collect();
    assert_eq!(warnings.len(), 1, "{diags:?}");
    assert!(warnings[0].message.contains("err"), "{warnings:?}");
    let binding_start = src.find("as err").expect("catch binding");
    assert_eq!(warnings[0].span.start, binding_start, "{warnings:?}");
    assert_eq!(warnings[0].span.end, binding_start + "as err".len());
    assert_eq!(warnings[0].notes.len(), 1, "{warnings:?}");
    assert_eq!(
        warnings[0].notes[0].message,
        "help: if no arm needs the shared error, write bare `catch:`"
    );
}

#[test]
fn ordinary_catch_handler_keeps_the_generic_unused_binding_warning() {
    let src = r#"error A(str)
fn find() -> A!int:
	return A("failure")
fn main():
	value = find() catch as err:
		0
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    let warning = &diags[0];
    let binding_start = src.find("as err").expect("catch binding") + "as ".len();
    assert_eq!(warning.span.start, binding_start, "{warning:?}");
    assert_eq!(warning.span.end, binding_start + "err".len());
    assert!(warning.notes.is_empty(), "{warning:?}");
}

#[test]
fn unrelated_unused_binding_has_no_catch_help() {
    let src = "fn main():\n\tfor i in range(0, 1):\n\t\tprint(\"x\")\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, DiagCode::DeadStore);
    assert_eq!(diags[0].span.start, src.find("for i").unwrap());
    assert_eq!(diags[0].span.end, src.len());
    assert!(diags[0].notes.is_empty(), "{diags:?}");
}

#[test]
fn catch_binding_use_in_any_arm_suppresses_the_warning() {
    let src = r#"error A
error B
fn find() -> (A | B)!int:
	return A
fn main():
	value = find() catch as err:
		A: match err:
			A: 1
			_: 2
		_: 3
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn catch_shared_binding_is_visible_in_a_wildcard_arm() {
    let src = r#"error A
error B
fn find() -> (A | B)!int:
	return B
fn main():
	value = find() catch as err:
		A: 1
		_: match err:
			A: 2
			B: 3
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn bare_catch_has_no_binding_warning() {
    let src = r#"error A(str)
fn find() -> A!int:
	return A("failure")
fn main():
	value = find() catch:
		A(_): 0
	print(value)
"#;
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn qualified_error_members_construct_declared_errors() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\n\tInvalidUtf8(code: int, message: str)\nfn main():\n\tunit = IoError.Eof\n\tpositional = IoError.ReadFailed(\"bad\")\n\tnamed = IoError.InvalidUtf8(message=\"bad\", code=1)\n";
    let (tirs, context) = run(src).expect("qualified members should construct");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");

    for (index, expected) in ["IoError.Eof", "IoError.ReadFailed", "IoError.InvalidUtf8"]
        .into_iter()
        .enumerate()
    {
        let decl = main.var_decl_view(stmt_at(main, index));
        let inst = main.inst(decl.initializer);
        assert_eq!(inst.tag, TirTag::EnumLit);
        assert_eq!(pool.kind(inst.ty), TypeKind::DeclaredError);
        assert_eq!(pool.display(inst.ty).to_string(), expected);
    }
    let named = main.var_decl_view(stmt_at(main, 2)).initializer;
    let fields: Vec<_> = main
        .enum_lit_view(named)
        .fields()
        .map(|(index, _)| index)
        .collect();
    assert_eq!(fields, [0, 1]);
}

#[test]
fn qualified_error_payload_diagnostics_match_unqualified_errors() {
    let declarations =
        "errors IoError:\n\tEof\n\tReadFailed(str)\n\tInvalidUtf8(code: int, message: str)\n";
    let cases = [
        (
            "fn main():\n\tvalue = IoError.ReadFailed(\"bad\", \"extra\")\n",
            DiagCode::UnknownVariantField,
        ),
        (
            "fn main():\n\tvalue = IoError.InvalidUtf8(code=1)\n",
            DiagCode::MissingVariantFields,
        ),
        (
            "fn main():\n\tvalue = IoError.ReadFailed(1)\n",
            DiagCode::TypeMismatch,
        ),
        (
            "fn main():\n\tvalue = IoError.InvalidUtf8(code=1, message=\"bad\", other=2)\n",
            DiagCode::UnknownVariantField,
        ),
        (
            "fn main():\n\tvalue = IoError.InvalidUtf8(code=1, code=2, message=\"bad\")\n",
            DiagCode::DuplicateVariantField,
        ),
        (
            "fn main():\n\tvalue = IoError.Eof()\n",
            DiagCode::UnitVariantConstructed,
        ),
    ];

    for (body, expected) in cases {
        let src = format!("{declarations}{body}");
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 1, "{src:?}: {diags:?}");
        assert_eq!(diags[0].code, expected, "{src:?}: {diags:?}");
    }
}

#[test]
fn standalone_error_mixed_fields_emit_only_parser_diagnostic() {
    let src = "error E(a: int)\nfn main():\n\tvalue = E(1, a=2)\n";
    let mut pool = InternPool::new();
    let (ast, parse_diags) = crate::parse::parse_source(src, &mut pool).expect("parse recovers");
    let mut sink = DiagSink::new();
    for diag in parse_diags {
        sink.emit(diag);
    }
    let uir = astgen::generate(&ast, &mut pool, &mut sink);
    let mut context = CompilationContext::new();
    let _ = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        src,
        Path::new("<test>"),
        &mut context,
    );
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::ParseError);
    assert!(
        diags[0]
            .message
            .contains("positional and named error payload fields cannot be mixed")
    );
}

#[test]
fn qualified_error_named_payload_rejects_braced_construction() {
    let src = "errors IoError:\n\tInvalidUtf8(code: int, message: str)\nfn main():\n\tvalue = IoError.InvalidUtf8{code=1, message=\"bad\"}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(diags[0].message.contains("IoError.InvalidUtf8"));
    assert!(diags[0].message.contains("cannot use braced construction"));
}

#[test]
fn qualified_error_unit_member_rejects_empty_braces() {
    let src = "errors IoError:\n\tEof\nfn main():\n\tvalue = IoError.Eof{}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(diags[0].message.contains("IoError.Eof"));
    assert!(diags[0].message.contains("cannot use braced construction"));
}

#[test]
fn qualified_error_braces_are_rejected_before_bound_root_recovery() {
    let src = "errors IoError:\n\tInvalidUtf8(code: int, message: str)\nfn main():\n\tIoError = 7\n\tvalue = IoError.InvalidUtf8{code=1, message=\"bad\"}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(diags[0].message.contains("IoError.InvalidUtf8"));
    assert!(diags[0].message.contains("cannot use braced construction"));
}

#[test]
fn value_bindings_shadow_error_family_aliases_and_members() {
    let src = "errors IoError:\n\tEof\nfn param(IoError: int, Eof: int) -> int:\n\treturn IoError + Eof\nfn main():\n\tIoError = 7\n\tEof = 8\n\talias = IoError\n\tmember = Eof\n\ttotal = param(IoError, Eof)\n";
    let (tirs, context) = run(src).expect("bound values should win over error family names");
    let pool = context.pool();
    let param = tir_named(&tirs, pool, "param");
    let ret = stmt_at(param, 0);
    let TirData::UnOp(operand) = param.inst(ret).data else {
        panic!("return must have an operand")
    };
    assert_eq!(param.inst(operand).ty, pool.int());

    let main = tir_named(&tirs, pool, "main");
    for statement in [2, 3] {
        let value = main.var_decl_view(stmt_at(main, statement)).initializer;
        assert_eq!(main.inst(value).tag, TirTag::Var);
        assert_eq!(main.inst(value).ty, pool.int());
    }
}

#[test]
fn unbound_error_family_candidates_analyze_arguments() {
    for expression in ["IoError(missing)", "Eof(missing)"] {
        let src = format!("errors IoError:\n\tEof\nfn main():\n\tvalue = {expression}\n");
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 2, "{expression}: {diags:?}");
        assert!(
            diags.iter().any(|diag| {
                diag.code == DiagCode::UndefinedVariable
                    && diag.message.contains("undefined variable: 'missing'")
            }),
            "{expression}: {diags:?}"
        );
    }
}

#[test]
fn qualified_error_bare_member_requires_family_qualification() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn main():\n\tvalue = Eof\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UndefinedVariable);
    assert!(diags[0].message.contains("IoError.Eof"));
    assert!(!diags[0].message.contains("undefined variable"));
}

#[test]
fn qualified_error_family_alias_is_not_a_value_or_constructor() {
    for expression in ["IoError", "IoError()", "IoError(\"bad\")"] {
        let src = format!(
            "errors IoError:\n\tEof\n\tReadFailed(str)\nfn main():\n\tvalue = {expression}\n"
        );
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 1, "{expression}: {diags:?}");
        assert_eq!(diags[0].code, DiagCode::TypeMismatch);
        assert!(diags[0].message.contains("error-set alias"));
        assert!(diags[0].message.contains("IoError.Eof"));
    }
}

#[test]
fn qualified_error_unknown_member_lists_available_members() {
    for expression in ["IoError.Unknown", "IoError.Unknown()"] {
        let src = format!(
            "errors IoError:\n\tEof\n\tReadFailed(str)\n\tInvalidUtf8(code: int, message: str)\nfn main():\n\tvalue = {expression}\n"
        );
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 1, "{expression}: {diags:?}");
        assert_eq!(diags[0].code, DiagCode::UnknownVariant);
        for member in ["Eof", "ReadFailed", "InvalidUtf8"] {
            assert!(diags[0].message.contains(member), "{diags:?}");
        }
    }
}

#[test]
fn qualified_error_bound_family_root_preserves_field_access() {
    let src = "errors IoError:\n\tEof\nstruct Holder:\n\tfield: int\nfn main():\n\tIoError = Holder{field=7}\n\tvalue = IoError.field\n";
    let (tirs, context) = run(src).expect("a bound family root should remain a value");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let value = main.var_decl_view(stmt_at(main, 1)).initializer;
    assert_eq!(main.inst(value).tag, TirTag::FieldAccess);
    assert_eq!(main.inst(value).ty, pool.int());
}

#[test]
fn qualified_error_bound_family_root_payload_call_is_not_family_construction() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn main():\n\tIoError = 7\n\tvalue = IoError.ReadFailed(\"bad\")\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::TypeMismatch);
    assert!(diags[0].message.contains("'IoError' is a bound value"));
    assert!(!diags[0].message.contains("IoError.ReadFailed"));
}

#[test]
fn qualified_error_bound_root_unknown_payload_calls_are_not_callable() {
    for expression in ["IoError.Unknown()", "IoError.Unknown(\"bad\")"] {
        let src =
            format!("errors IoError:\n\tEof\nfn main():\n\tIoError = 7\n\tvalue = {expression}\n");
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 1, "{expression}: {diags:?}");
        assert_eq!(diags[0].code, DiagCode::TypeMismatch);
        assert!(
            diags[0].message.contains("'IoError' is a bound value"),
            "{expression}: {diags:?}"
        );
    }
}

#[test]
fn qualified_error_unknown_uppercase_receiver_keeps_value_fallback() {
    for expression in ["Missing.Member", "Missing.Member()"] {
        let src = format!("fn main():\n\tvalue = {expression}\n");
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 1, "{expression}: {diags:?}");
        assert_eq!(diags[0].code, DiagCode::UndefinedVariable);
        assert!(diags[0].message.contains("undefined variable: 'Missing'"));
    }
}

#[test]
fn qualified_error_match_rejects_bare_members_aliases_and_unknown_members() {
    let declarations = "errors IoError:\n\tEof\n\tReadFailed(str)\n";
    let cases = [
        ("Eof", DiagCode::UnknownMatchVariant, "must be qualified"),
        ("IoError", DiagCode::TypeMismatch, "error-set alias"),
        (
            "IoError.Unknown",
            DiagCode::UnknownMatchVariant,
            "members: 'Eof', 'ReadFailed'",
        ),
    ];
    for (pattern, expected_code, expected_message) in cases {
        let src = format!(
            "{declarations}fn read() -> IoError!str:\n\treturn IoError.Eof\nfn main():\n\tvalue = read() catch:\n\t\t{pattern}: \"bad\"\n\t\t_: \"other\"\n\tprint(value)\n"
        );
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert_eq!(diags.len(), 1, "{pattern}: {diags:?}");
        assert_eq!(diags[0].code, expected_code, "{pattern}: {diags:?}");
        assert!(
            diags[0].message.contains(expected_message),
            "{pattern}: {diags:?}"
        );
    }
}

#[test]
fn invalid_error_family_members_do_not_crash_match_diagnostics() {
    let cases = [
        ("IoError", DiagCode::TypeMismatch, "error-set alias"),
        ("Eof", DiagCode::UnknownMatchVariant, "must be qualified"),
    ];
    for (pattern, expected_code, expected_message) in cases {
        let src = format!(
            "errors IoError:\n\tBad(Missing)\n\tEof\nerror A\nfn read() -> A!int:\n\treturn A\nfn main():\n\tvalue = read() catch:\n\t\t{pattern}: 0\n\t\t_: 1\n\tprint(value)\n"
        );
        let (_tirs, diags, _pool) = run_with_errors(&src);
        assert!(
            diags.iter().any(|diag| {
                diag.code == expected_code && diag.message.contains(expected_message)
            }),
            "{pattern}: {diags:?}"
        );
    }
}

#[test]
fn unknown_uppercase_root_named_args_use_plain_call_diagnostic() {
    let src = "fn main():\n\tvalue = Missing.Create(value=1)\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 2, "unexpected diagnostics: {diags:?}");
    assert!(diags.iter().any(|diag| {
        diag.code == DiagCode::UndefinedVariable
            && diag.message.contains("undefined variable: 'Missing'")
    }));
    let named_arg = diags
        .iter()
        .find(|diag| diag.code == DiagCode::NamedArgInParens)
        .expect("plain named-argument diagnostic");
    assert_eq!(
        named_arg.message,
        "named arguments are not supported — pass arguments positionally"
    );
    assert!(!named_arg.message.contains("braces"));
    assert!(!named_arg.message.contains("named variants"));
}

#[test]
fn duplicate_error_family_member_emits_only_declaration_diagnostic() {
    let src = "errors IoError:\n\tEof\n\tEof\nfn read() -> IoError!str:\n\treturn IoError.Eof\nfn main():\n\tvalue = read()\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::DuplicateVariant);
}

#[test]
fn unknown_error_member_type_lists_available_members() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn take(value: IoError.Missing):\n\treturn\nfn main():\n\tvalue = 1\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UnknownVariant);
    assert!(diags[0].message.contains("'Eof'"), "{diags:?}");
    assert!(diags[0].message.contains("'ReadFailed'"), "{diags:?}");
}

#[test]
fn unknown_error_member_braces_report_member_before_delimiter() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn main():\n\tvalue = IoError.Missing{code=1}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UnknownVariant);
    assert!(diags[0].message.contains("'Eof'"), "{diags:?}");
    assert!(diags[0].message.contains("'ReadFailed'"), "{diags:?}");
    assert!(!diags[0].message.contains("braced construction"));
}

#[test]
fn duplicate_short_member_constructions_list_all_qualifications() {
    let src = "errors IoError:\n\tNotFound\nerrors ParseError:\n\tNotFound\nfn main():\n\tvalue = NotFound\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(diags.len(), 1, "unexpected diagnostics: {diags:?}");
    assert_eq!(diags[0].code, DiagCode::UndefinedVariable);
    assert!(diags[0].message.contains("IoError.NotFound"), "{diags:?}");
    assert!(
        diags[0].message.contains("ParseError.NotFound"),
        "{diags:?}"
    );
}

#[test]
fn error_family_alias_expands_in_error_union() {
    let declarations =
        "errors IoError:\n\tEof\n\tReadFailed(str)\n\tInvalidUtf8(code: int, message: str)\n";
    let alias = "fn alias_order() -> IoError!str:\n\treturn \"ok\"\n";
    let explicit = "fn explicit_order() -> (IoError.Eof | IoError.ReadFailed | IoError.InvalidUtf8)!str:\n\treturn \"ok\"\n";

    for (src, first, second) in [
        (
            format!("{declarations}{alias}{explicit}"),
            "alias_order",
            "explicit_order",
        ),
        (
            format!("{declarations}{explicit}{alias}"),
            "explicit_order",
            "alias_order",
        ),
    ] {
        let (tirs, context) = run(&src).expect("alias and explicit set should resolve");
        let pool = context.pool();
        let first = tir_named(&tirs, pool, first).return_type;
        let second = tir_named(&tirs, pool, second).return_type;
        assert_eq!(pool.kind(first), TypeKind::ErrorUnion);
        assert_ne!(first, second);
        assert!(pool.compatible(first, second));

        let union = pool.error_union_view(first);
        assert_eq!(union.success, pool.str_());
        let members = pool.error_set_view(union.error_set).members;
        let names: Vec<_> = members
            .iter()
            .map(|&member| pool.display(member).to_string())
            .collect();
        assert_eq!(
            names,
            ["IoError.Eof", "IoError.ReadFailed", "IoError.InvalidUtf8"]
        );
    }
}

#[test]
fn singleton_error_family_value_matches_family_annotation() {
    let src = "errors F:\n\tA\nfn take(value: F):\n\treturn\nfn main():\n\ttake(F.A)\n";
    run(src).expect("a singleton member must be compatible with its family");
}

#[test]
fn inout_error_union_rejects_narrower_mutable_slot() {
    let src = "errors F:\n\tA\n\tB\nfn widen(inout value: F!int):\n\treturn\nfn member() -> F.A!int:\n\treturn F.A\nfn main():\n\tmut value = member()\n\twiden(&value)\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert!(
        diags.iter().any(|diag| diag.code == DiagCode::TypeMismatch),
        "inout must reject a narrower mutable error-set slot: {diags:?}"
    );
}

#[test]
fn error_union_alias_and_explicit_set_are_call_compatible() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn take(value: (IoError.Eof | IoError.ReadFailed)!str):\n\treturn\nfn alias() -> IoError!str:\n\treturn \"ok\"\nfn main():\n\ttake(alias())\n";
    run(src).expect("alias and explicit member-set results must be call-compatible");
}

#[test]
fn error_union_alias_and_explicit_set_join_in_match() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\nfn alias() -> IoError!str:\n\treturn \"ok\"\nfn explicit() -> (IoError.Eof | IoError.ReadFailed)!str:\n\treturn \"ok\"\nfn main():\n\tvalue = match true:\n\t\ttrue: alias()\n\t\tfalse: explicit()\n";
    run(src).expect("alias and explicit-set results must join in a match");
}

#[test]
fn error_family_alias_is_error_set_type() {
    let src = "errors IoError:\n\tEof\n\tReadFailed(str)\n\tInvalidUtf8(code: int, message: str)\nfn report(err: IoError):\n\treturn\n";
    let (tirs, context) = run(src).expect("error-set parameter should resolve");
    let pool = context.pool();
    let ty = tir_named(&tirs, pool, "report").params[0].ty;

    assert_eq!(pool.kind(ty), TypeKind::ErrorSet);
    assert_eq!(
        pool.display(ty).to_string(),
        "IoError.Eof | IoError.ReadFailed | IoError.InvalidUtf8"
    );
    let members = pool.error_set_view(ty).members;
    let names: Vec<_> = members
        .iter()
        .map(|&member| pool.display(member).to_string())
        .collect();
    assert_eq!(
        names,
        ["IoError.Eof", "IoError.ReadFailed", "IoError.InvalidUtf8"]
    );
}

#[test]
fn error_family_member_short_name_is_not_a_type() {
    let src = "errors IoError:\n\tEof\nfn report(err: Eof):\n\treturn\n";
    let diags = run(src).expect_err("short family member names are not types");
    assert!(
        diags.iter().any(|diag| diag.code == DiagCode::UnknownType),
        "unexpected diagnostics: {diags:?}"
    );
}

#[test]
fn unknown_error_member_after_duplicate_lists_all_source_members() {
    let src = "errors IoError:\n\tEof\n\tEof\nfn take(value: IoError.Missing):\n\treturn\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    let diag = diags
        .iter()
        .find(|diag| diag.code == DiagCode::UnknownVariant)
        .expect("unknown family member diagnostic");
    assert_eq!(
        diag.message,
        "error family 'IoError' has no member 'Missing' (members: 'Eof', 'Eof')"
    );
}

#[test]
fn uppercase_method_and_unknown_call_fallbacks_stay_compatible() {
    let (tirs, context) = run("fn main():\n\tS = \"hi\"\n\tlength = S.len()\n")
        .expect("uppercase values retain method calls");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let length = main.var_decl_view(stmt_at(main, 1)).initializer;
    assert_eq!(main.inst(length).tag, TirTag::StrLen);

    for (source, expected_code, expected_message) in [
        (
            "fn main():\n\tvalue = Missing(1)\n",
            DiagCode::UndefinedFunction,
            "undefined function: 'Missing'",
        ),
        (
            "fn main():\n\tvalue = Missing\n",
            DiagCode::UndefinedVariable,
            "undefined variable: 'Missing'",
        ),
    ] {
        let (_tirs, diags, _pool) = run_with_errors(source);
        assert_eq!(diags.len(), 1, "{source}: {diags:?}");
        assert_eq!(diags[0].code, expected_code);
        assert_eq!(diags[0].message, expected_message);
    }

    let (tirs, context) = run("error E\nfn main():\n\tE = 7\n\tvalue = E\n")
        .expect("bound values shadow error constructors");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let value = main.var_decl_view(stmt_at(main, 1)).initializer;
    assert_eq!(main.inst(value).tag, TirTag::Var);
    assert_eq!(main.inst(value).ty, pool.int());

    let (tirs, context) = run("errors IoError:\n\tEof\nfn main():\n\tvalue = IoError.Eof\n")
        .expect("qualified error-family source forms stay resolved");
    let pool = context.pool();
    let main = tir_named(&tirs, pool, "main");
    let value = main.var_decl_view(stmt_at(main, 0)).initializer;
    assert_eq!(main.inst(value).tag, TirTag::EnumLit);
    assert_eq!(pool.display(main.inst(value).ty).to_string(), "IoError.Eof");
}

#[test]
fn invalid_direct_recovery_states_cannot_construct_nominal_errors() {
    for recovery in [
        ryo_core::uir::UirCandidateRecovery::MethodCall,
        ryo_core::uir::UirCandidateRecovery::RejectedSyntax,
    ] {
        let mut pool = InternPool::new();
        let error = pool.intern_str("E");
        let main = pool.intern_str("main");
        let mut builder = ryo_core::uir::UirBuilder::new();
        builder.add_error_decl(ryo_core::uir::UirErrorDecl {
            name: error,
            payload: ryo_core::uir::UirEnumVariant {
                name: error,
                name_span: sp(),
                kind: ryo_core::types::VariantKind::Unit,
                fields: vec![],
                span: sp(),
            },
            family: None,
            span: sp(),
            source_index: 0,
        });
        let one = builder.int_literal(1, sp());
        let candidate = builder.error_construct(
            error,
            None,
            None,
            ryo_core::uir::UirVariantForm {
                positional: true,
                named_parens: false,
                mixed_fields: false,
                recovery,
            },
            &[(0, one)],
            sp(),
        );
        let statement = builder.unary(InstTag::ExprStmt, candidate, sp());
        builder.add_function(main, vec![], None, &[statement], sp());
        let uir = builder.finish().with_layout_context(&pool);
        let mut context = CompilationContext::with_pool(pool);
        let mut sink = DiagSink::new();
        let tirs = analyze(
            &uir,
            &mut sink,
            "",
            std::path::Path::new("<test>"),
            &mut context,
        );
        assert!(
            sink.into_diags().is_empty(),
            "unexpected diagnostics for {recovery:?}"
        );
        let main = tir_named(&tirs, context.pool(), "main");
        assert!(
            main.instructions
                .iter()
                .all(|inst| inst.tag != TirTag::EnumLit)
        );
    }
}

#[test]
fn rejected_error_family_braces_analyze_payload_once() {
    let src = "errors IoError:\n\tInvalid(code: int)\nfn main():\n\tvalue = IoError.Invalid{code=missing}\n";
    let (_tirs, diags, _pool) = run_with_errors(src);
    assert_eq!(count_code(&diags, DiagCode::TypeMismatch), 1, "{diags:?}");
    assert_eq!(
        count_code(&diags, DiagCode::UndefinedVariable),
        1,
        "{diags:?}"
    );
    assert_eq!(diags.len(), 2, "{diags:?}");
}

#[test]
fn sema_error_families_resolve_members_and_signatures() {
    let src = "pub errors IoError:\n\tEof\n\tReadFailed(str)\n\nfn explicit() -> IoError!str:\n\treturn \"ok\"\n\nfn inferred() -> !str:\n\treturn IoError.Eof\n";
    let (uir, _pool, astgen_diags) = lower(src);
    assert!(astgen_diags.is_empty(), "{astgen_diags:?}");
    assert_eq!(
        uir.error_families[0].visibility,
        ast::DeclVisibility::Public
    );

    let (tirs, context) = run(src).expect("family members and signatures resolve");
    let pool = context.pool();
    let explicit = tir_named(&tirs, pool, "explicit").return_type;
    let inferred = tir_named(&tirs, pool, "inferred").return_type;
    assert_eq!(pool.kind(explicit), TypeKind::ErrorUnion);
    assert_eq!(
        pool.display(pool.error_union_view(explicit).error_set)
            .to_string(),
        "IoError.Eof | IoError.ReadFailed"
    );
    assert_eq!(pool.display(inferred).to_string(), "IoError.Eof!str");
}

#[test]
fn large_error_family_uses_indexed_member_links() {
    const MEMBER_COUNT: usize = 512;
    let mut src = String::from("errors IoError:\n");
    for index in 0..MEMBER_COUNT {
        src.push_str(&format!("\tMember{index:03}\n"));
    }
    src.push_str(
        "fn alias(value: IoError):\n\treturn\nfn take(value: IoError.Missing):\n\treturn\nfn main():\n\tvalue = IoError.Member511\n",
    );

    let (uir, mut pool, astgen_diags) = lower(&src);
    assert!(astgen_diags.is_empty(), "{astgen_diags:?}");
    assert_eq!(uir.error_decls.len(), MEMBER_COUNT);
    for (index, decl) in uir.error_decls.iter().enumerate() {
        let member = u32::try_from(index).expect("member index fits u32");
        assert_eq!(
            decl.family,
            Some(ryo_core::uir::UirErrorMemberLink { family: 0, member })
        );
    }

    let mut sink = DiagSink::new();
    let mut context = CompilationContext::new();
    let tirs = analyze_with_pool(
        &uir,
        &mut pool,
        &mut sink,
        &src,
        std::path::Path::new("<test>"),
        &mut context,
    );
    let diags = sink.into_diags();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, DiagCode::UnknownVariant);
    assert!(diags[0].message.contains("has no member 'Missing'"));
    assert!(diags[0].message.contains("'Member000'"));
    assert!(diags[0].message.contains("'Member511'"));

    let alias = tir_named(&tirs, &pool, "alias");
    assert_eq!(
        pool.error_set_view(alias.params[0].ty).members.len(),
        MEMBER_COUNT
    );
    let main = tir_named(&tirs, &pool, "main");
    let value = main.var_decl_view(stmt_at(main, 0)).initializer;
    assert_eq!(main.inst(value).tag, TirTag::EnumLit);
    assert_eq!(
        pool.display(main.inst(value).ty).to_string(),
        "IoError.Member511"
    );
}

#[test]
fn unknown_family_member_payload_errors_still_surface() {
    let (_tirs, diags, _pool) = run_with_errors(
        "errors IoError:\n\tEof\nfn main():\n\tvalue = IoError.Missing(missing_name)\n",
    );
    assert_eq!(count_code(&diags, DiagCode::UnknownVariant), 1, "{diags:?}");
    assert_eq!(
        count_code(&diags, DiagCode::UndefinedVariable),
        1,
        "the payload must be analyzed before the unknown-member recovery: {diags:?}"
    );
}

#[test]
fn active_error_family_member_cycle_is_diagnosed() {
    let (_tirs, diags, _pool) = run_with_errors(
        "errors Io:\n\tEof(Io!int)\n\tOther\nstruct Holder:\n\tvalue: Io.Eof\nfn main():\n\treturn\n",
    );
    assert_eq!(count_code(&diags, DiagCode::InfiniteSize), 1, "{diags:?}");
}

#[test]
fn direct_error_self_cycle_does_not_access_undefined_layout() {
    let (_tirs, diags, _pool) = run_with_errors("error A(A!int)\nfn main():\n\treturn\n");
    assert_eq!(count_code(&diags, DiagCode::InfiniteSize), 1, "{diags:?}");
}
