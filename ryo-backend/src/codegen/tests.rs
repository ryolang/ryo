use super::*;
use cranelift::codegen::ir::Value as ClifValue;
use ryo_core::tir::{ParamMode, Tir, TirBuilder};
use ryo_core::types::InternPool;
use target_lexicon::Triple;

/// M11 enum codegen harness: run the full frontend pipeline over `src`
/// and lower with JIT codegen, returning the rendered CLIF. Mirrors the
/// `clif_of` helpers in the `tests/clif_*.rs` integration suites (kept
/// inline here because the enum codegen tests are unit tests in this
/// module, per the M11 plan).
pub(super) fn clif_of(src: &str) -> String {
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let mut codegen = Codegen::new_jit().expect("JIT codegen should initialize");
    codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("codegen should succeed")
}

/// AOT-compile `src` and return the object file bytes, for assertions
/// on the emitted symbol/data surface (runtime-callee names and .rodata
/// strings do not survive in CLIF text).
fn object_bytes(src: &str) -> Vec<u8> {
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let mut codegen = Codegen::new_aot(Triple::host()).expect("AOT codegen should initialize");
    codegen
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect("compile should succeed");
    codegen.finish().expect("object emission should succeed")
}

fn analyze(
    src: &str,
) -> (
    Vec<Tir>,
    Vec<ryo_core::flow::Flow>,
    ryo_core::compilation::CompilationContext,
    ryo_core::ownership::OwnershipSidecar,
) {
    let mut context = ryo_core::compilation::CompilationContext::new();
    let (tirs, flows, sidecar) = analyze_in_context(src, &mut context);
    (tirs, flows, context, sidecar)
}

fn analyze_in_context(
    src: &str,
    context: &mut ryo_core::compilation::CompilationContext,
) -> (
    Vec<Tir>,
    Vec<ryo_core::flow::Flow>,
    ryo_core::ownership::OwnershipSidecar,
) {
    let source_id = context.register_source(std::path::PathBuf::from("test.ryo"), src.into());
    let (ast, parse_diags) = {
        let (source, pool) = context.source_and_pool_mut(source_id).expect("source");
        ryo_frontend::parse::parse_source(source, pool).expect("parse")
    };
    assert!(parse_diags.is_empty(), "parse should succeed");
    let mut astgen_sink = ryo_core::diag::DiagSink::new();
    let uir = ryo_frontend::astgen::generate(&ast, context.pool_mut(), &mut astgen_sink);
    let mut sema_sink = ryo_core::diag::DiagSink::new();
    let tirs = ryo_frontend::sema::analyze(
        &uir,
        &mut sema_sink,
        src,
        std::path::Path::new("test.ryo"),
        context,
    );
    assert!(!sema_sink.has_errors(), "sema should succeed");
    let flows: Vec<ryo_core::flow::Flow> = tirs
        .iter()
        .map(|t| ryo_core::flow::Flow::build(t, context.pool()))
        .collect();
    let mut ownership_sink = ryo_core::diag::DiagSink::new();
    let sidecar =
        ryo_frontend::ownership::check(&tirs, &flows, context.pool(), &mut ownership_sink);
    assert!(!ownership_sink.has_errors(), "ownership should succeed");
    (tirs, flows, sidecar)
}

#[test]
fn same_named_declarations_emit_distinct_symbols_and_calls() {
    let src = "fn main():\n\tassert(helper(2) == 42, \"helper result\")\n\nfn helper(n: int) -> int:\n\tif n == 0:\n\t\treturn 42\n\treturn helper(n - 1)\n";
    let (mut tirs, _flows, context, _sidecar) = analyze(src);
    let pool = context.pool();
    assert_eq!(pool.str(tirs[0].name), "main");
    let helper_decl = tirs[1].decl;
    tirs[1].name = tirs[0].name;
    let flows: Vec<_> = tirs
        .iter()
        .map(|tir| ryo_core::flow::Flow::build(tir, pool))
        .collect();
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = ryo_frontend::ownership::check(&tirs, &flows, pool, &mut sink);
    assert!(!sink.has_errors(), "ownership should succeed");

    for optimized in [true, false] {
        let mut jit =
            Codegen::new_jit_with_optimizations(optimized).expect("JIT codegen should initialize");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &sidecar, false)
            .expect("equal source names must not collide");
        assert_eq!(jit.execute(main, &[]).expect("execution"), 0);

        let mut aot = Codegen::new_aot_with_optimizations(Triple::host(), optimized)
            .expect("AOT codegen should initialize");
        let (entry, _) = aot
            .compile(&tirs, &flows, pool, &sidecar, false)
            .expect("AOT compilation should accept equal source names");
        let symbol = format!("__ryo_fn_{}_main", helper_decl.index());
        let declarations = aot.module.declarations();
        let entry_declaration = declarations.get_function_decl(entry);
        assert_eq!(entry_declaration.name.as_deref(), Some("main"));
        assert_eq!(entry_declaration.linkage, Linkage::Export);
        let helper_declaration = declarations
            .get_functions()
            .find(|(_, declaration)| declaration.name.as_deref() == Some(symbol.as_str()))
            .expect("helper declaration")
            .1;
        assert_eq!(helper_declaration.linkage, Linkage::Local);
        assert_ne!(entry_declaration.signature, helper_declaration.signature);
        let exported_main = declarations
            .get_functions()
            .filter(|(_, declaration)| {
                declaration.name.as_deref() == Some("main")
                    && declaration.linkage == Linkage::Export
            })
            .count();
        assert_eq!(exported_main, 1);

        let object = aot.finish().expect("object emission should succeed");
        assert!(
            object
                .windows(symbol.len())
                .any(|window| window == symbol.as_bytes()),
            "object must contain the declaration-derived helper symbol {symbol}"
        );
    }
}

#[test]
fn backend_rejects_direct_calls_to_runtime_dispatched_names() {
    let src = "fn emit(text: str):\n\tprint(text)\n\nfn main():\n\temit(\"user\")\n";
    let (mut tirs, _flows, mut context, _sidecar) = analyze(src);
    let pool = context.pool_mut();
    let emit = tirs[0].decl;
    let print = pool.intern_str("print");
    tirs[0].name = print;
    let mut renamed_call = false;
    for index in 1..tirs[1].instructions.len() {
        let r = ryo_core::tir::TirRef::from_raw(u32::try_from(index).unwrap());
        if tirs[1].inst(r).tag == ryo_core::tir::TirTag::Call
            && tirs[1].call_view(r).callee == Some(emit)
        {
            let range = match tirs[1].inst(r).data {
                ryo_core::tir::TirData::Extra(range) => range,
                _ => unreachable!("calls carry an extra range"),
            };
            tirs[1].extra[range.offset as usize + 2] = print.raw();
            renamed_call = true;
            break;
        }
    }
    assert!(
        renamed_call,
        "the fixture must retain its resolved callee ID"
    );
    let flows: Vec<_> = tirs
        .iter()
        .map(|tir| ryo_core::flow::Flow::build(tir, pool))
        .collect();
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = ryo_frontend::ownership::check(&tirs, &flows, pool, &mut sink);
    assert!(!sink.has_errors(), "ownership should succeed");

    let error = Codegen::new_jit()
        .expect("JIT codegen should initialize")
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect_err("a resolved user call must not be intercepted by runtime name dispatch");
    assert!(
        error.contains("conflicts with backend runtime dispatch"),
        "{error}"
    );
}

#[test]
fn backend_rejects_stale_call_payload_before_decoding() {
    let (mut tirs, flows, context, sidecar) = analyze("fn main():\n\tprint(1)\n");
    let pool = context.pool();
    let call = tirs[0]
        .instructions
        .iter_mut()
        .find(|inst| inst.tag == ryo_core::tir::TirTag::Call)
        .expect("call instruction");
    match &mut call.data {
        ryo_core::tir::TirData::Extra(range) => range.offset = u32::MAX,
        _ => unreachable!("calls carry an extra range"),
    }

    let error = Codegen::new_jit()
        .expect("JIT codegen should initialize")
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect_err("a stale call payload must fail validation without being decoded");
    assert!(error.contains("backend binding validation"), "{error}");
    assert!(error.contains("different typed body"), "{error}");
}

#[test]
fn declaration_errors_use_compatibility_names() {
    let src = "fn first() -> int:\n\treturn 1\n\nfn second(n: int) -> int:\n\treturn n\n\nfn main():\n\tprint(first())\n";
    let (mut tirs, _flows, mut context, _sidecar) = analyze(src);
    let pool = context.pool_mut();
    tirs.truncate(2);
    let helper = pool.intern_str("helper");
    tirs[0].name = helper;
    tirs[1].name = helper;

    let mut foreign_context = ryo_core::compilation::CompilationContext::new();
    let source = foreign_context.register_source("foreign.ryo".into(), "fn helper".into());
    let mut uir = ryo_core::uir::Uir::new().with_layout_context(pool);
    uir.func_bodies.push(ryo_core::uir::FuncBody {
        name: helper,
        params: vec![],
        return_type: None,
        body: ryo_core::extra::ExtraRange { offset: 0, len: 0 },
        span: ryo_core::span::Span::in_source(source, 0, 4),
    });
    let foreign = foreign_context
        .semantic_parts()
        .1
        .register_declarations(&uir, pool)
        .unwrap()
        .functions[0];
    assert_eq!(tirs[0].decl.index(), foreign.index());
    assert_ne!(tirs[0].decl, foreign);
    tirs[1].decl = foreign;

    let flows: Vec<_> = tirs
        .iter()
        .map(|tir| ryo_core::flow::Flow::build(tir, pool))
        .collect();
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = ryo_frontend::ownership::check(&tirs, &flows, pool, &mut sink);
    assert!(!sink.has_errors(), "ownership should succeed");

    let error = Codegen::new_jit()
        .expect("JIT codegen should initialize")
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect_err("incompatible signatures for one generated symbol must fail");
    assert!(
        error.starts_with("Failed to declare function 'helper':"),
        "{error}"
    );
}

#[test]
fn backend_selects_cleanup_by_declaration_after_reorder() {
    let (mut tirs, mut flows, context, sidecar) = analyze(
        "fn helper():\n\tvalue = \"heap value that requires cleanup\" + \"!\"\n\nfn main():\n\thelper()\n",
    );
    tirs.reverse();
    flows.reverse();

    let checked = super::input::require_backend_input(&tirs, &flows, &sidecar, context.pool())
        .expect("reordering complete bodies must not misassociate cleanup");
    let body = checked
        .prepare_body(0)
        .expect("the reversed first body must remain valid");
    let (tir, _, cleanup, _) = body.into_parts();
    assert_eq!(cleanup.name, tir.name);
    assert_eq!(tir.decl, tirs[0].decl);
}

#[test]
fn backend_rejects_reversed_subtraction_from_a_transformed_flow() {
    let (tirs, flows, context, sidecar) = analyze("fn main():\n\tprint(9 - 4)\n");
    let (index, lhs, rhs) = tirs[0]
        .instructions
        .iter()
        .enumerate()
        .find_map(|(index, inst)| match inst.data {
            ryo_core::tir::TirData::BinOp { lhs, rhs }
                if inst.tag == ryo_core::tir::TirTag::ISub =>
            {
                Some((index, lhs, rhs))
            }
            _ => None,
        })
        .expect("subtraction instruction");
    let subtraction = ryo_core::flow::ValueId::from_tir(ryo_core::tir::TirRef::from_raw(
        u32::try_from(index).unwrap(),
    ));
    let transformed = flows[0]
        .transform()
        .replace_value(
            subtraction,
            ryo_core::tir::TirData::BinOp {
                lhs: ryo_core::flow::ValueId::from_tir(rhs),
                rhs: ryo_core::flow::ValueId::from_tir(lhs),
            },
        )
        .finish(context.pool())
        .expect("reversed subtraction remains availability-valid");

    let error = super::input::require_backend_input(
        &tirs,
        std::slice::from_ref(&transformed),
        &sidecar,
        context.pool(),
    )
    .err()
    .expect("TIR-backed emission must reject transformed operands");
    assert!(
        error.contains("Flow execution changed after publication; rebuild its source body"),
        "{error}"
    );
}

#[test]
fn backend_rejects_direct_parameter_concat_from_a_transformed_flow() {
    let (tirs, flows, context, sidecar) = analyze(
        "fn append(move p: str):\n\tmut value = \"heap\"\n\tvalue = value + \" suffix\"\n\tprint(value)\n\tprint(p)\n\nfn main():\n\tappend(\"heap payload\" + \"!\")\n",
    );
    let assignment = (1..tirs[0].instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == ryo_core::tir::TirTag::Assign)
        .expect("concat assignment");
    let concat = tirs[0].assign_view(assignment).value;
    assert_eq!(tirs[0].inst(concat).tag, ryo_core::tir::TirTag::StrConcat);
    let ryo_core::tir::TirData::BinOp { rhs, .. } = tirs[0].inst(concat).data else {
        unreachable!("concat carries binary operands");
    };
    assert!(
        sidecar
            .function(tirs[0].decl)
            .expect("append cleanup")
            .consumed_concat_lhs
            .iter()
            .any(Option::is_some),
        "the source-level local-Var path must remain consuming"
    );
    let transformed = flows[0]
        .transform()
        .replace_value(
            ryo_core::flow::ValueId::from_tir(concat),
            ryo_core::tir::TirData::BinOp {
                lhs: ryo_core::flow::ValueId::param(0),
                rhs: ryo_core::flow::ValueId::from_tir(rhs),
            },
        )
        .finish(context.pool())
        .expect("direct parameter concat remains availability-valid");

    let mut transformed_flows = flows.clone();
    transformed_flows[0] = transformed;
    let error =
        super::input::require_backend_input(&tirs, &transformed_flows, &sidecar, context.pool())
            .err()
            .expect("transformed direct parameter execution must be rejected before lowering");
    assert!(
        error.contains("Flow execution changed after publication; rebuild its source body"),
        "{error}"
    );
}

#[test]
fn backend_rejects_missing_cleanup_artifact_at_raw_input() {
    let (tirs, flows, context, _sidecar) = analyze("fn main():\n\tprint(1)\n");
    let sidecar = ryo_core::ownership::OwnershipSidecar::default();

    let error = super::input::require_backend_input(&tirs, &flows, &sidecar, context.pool())
        .err()
        .expect("raw backend input must reject a missing declaration cleanup");
    assert!(error.contains("missing cleanup artifact"), "{error}");
}

#[test]
fn backend_rejects_extra_cleanup_artifact_at_raw_input() {
    let (tirs, flows, mut context, mut sidecar) = analyze("fn main():\n\tprint(1)\n");
    let extra_name = context.pool_mut().intern_str("extra");
    sidecar
        .insert(
            ryo_core::declaration::DeclId::synthetic(0),
            ryo_core::ownership::FunctionSidecar::new(extra_name, 1),
        )
        .expect("extra cleanup insertion");

    let error = super::input::require_backend_input(&tirs, &flows, &sidecar, context.pool())
        .err()
        .expect("raw backend input must reject an unmatched cleanup artifact");
    assert!(error.contains("cleanup artifact per body"), "{error}");
}

#[test]
fn backend_rejects_cleanup_edited_after_publication() {
    let (tirs, flows, context, mut sidecar) = analyze("fn main():\n\tprint(1)\n");
    sidecar
        .function_mut(tirs[0].decl)
        .expect("main cleanup")
        .free_on_reassign
        .push(None);

    let error = super::input::require_backend_input(&tirs, &flows, &sidecar, context.pool())
        .err()
        .expect("editing a sealed artifact must invalidate it after declaration lookup");
    assert!(
        error.contains("cleanup changed after publication"),
        "{error}"
    );
}

#[test]
fn backend_rejects_duplicate_declaration_ids() {
    let (tirs, flows, context, sidecar) = analyze("fn main():\n\tprint(1)\n");
    let pool = context.pool();
    let tirs = vec![tirs[0].clone(), tirs[0].clone()];
    let flows = vec![flows[0].clone(), flows[0].clone()];

    let error = Codegen::new_jit()
        .expect("JIT codegen should initialize")
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect_err("one declaration identity cannot have two backend bodies");
    assert!(error.contains("duplicate declaration identity"), "{error}");
}

#[test]
fn recursion_and_tail_metadata_use_declaration_identity() {
    let src = "fn count_down(n: int) -> int:\n\tif n == 0:\n\t\treturn 0\n\treturn count_down(n - 1)\n\nfn main():\n\tassert(count_down(1) == 0, \"base case\")\n";
    let (mut tirs, _flows, context, _sidecar) = analyze(src);
    let pool = context.pool();
    let recursive = tirs[0].decl;
    let entry = tirs[1].decl;
    assert_ne!(recursive, entry);
    tirs[1].name = tirs[0].name;

    let sccs = super::recursion::scan_recursive_sccs(&tirs);
    assert!(sccs.contains_key(&recursive));
    assert!(!sccs.contains_key(&entry));

    let candidates = super::tail::scan_tail_call_candidates(&tirs, Some(entry));
    assert!(candidates.contains(&recursive));
    assert!(!candidates.contains(&entry));
    assert_eq!(pool.str(tirs[0].name), pool.str(tirs[1].name));
}

/// (a) `EnumLit` emits an i32 tag store at offset 0 followed by
/// field-wise payload stores at the pool-computed absolute offsets.
/// The 16-byte `Rectangle` payload sits at offset 8 (natural alignment)
/// — the stores must come from `EnumVariantView.offset`, never from
/// natural alignment assumptions.
#[test]
fn enum_lit_emits_tag_store_and_payload_stores_at_pool_offsets() {
    let src = "enum Shape:\n\tCircle(float)\n\tRectangle(width: float, height: float)\n\nfn main():\n\ts = Shape.Rectangle{width=1.0, height=2.0}\n";
    let (tirs, _mirs, context, _sidecar) = analyze(src);
    let pool = context.pool();
    // Expected offsets straight from the pool layout.
    let main = tirs
        .iter()
        .find(|t| pool.str(t.name) == "main")
        .expect("main should exist");
    let mut enum_ty = None;
    for inst in &main.instructions {
        if matches!(inst.tag, ryo_core::tir::TirTag::EnumLit) {
            enum_ty = Some(inst.ty);
        }
    }
    let enum_ty = enum_ty.expect("main should contain an EnumLit");
    let rect = pool
        .enum_view(enum_ty)
        .variants()
        .nth(1)
        .expect("Rectangle is the second variant");
    let expected: Vec<i64> = std::iter::once(0) // tag
        .chain(rect.fields.iter().map(|f| i64::from(f.offset)))
        .collect();

    let clif = clif_of(src);
    // CLIF prints `store v, base+off` and omits the `+off` when the
    // offset is 0 — the tag store at offset 0 parses as bare `base`.
    let store_offsets: Vec<i64> = clif
        .lines()
        .filter(|l| l.trim_start().starts_with("store "))
        .map(|l| l.trim_start())
        .map(|l| match l.split('+').nth(1) {
            Some(raw) => raw
                .split_whitespace()
                .next()
                .expect("offset immediate should follow the '+'")
                .parse()
                .unwrap_or_else(|e| panic!("store offset should be decimal: {e:?} in {l:?}")),
            None => 0,
        })
        .collect();
    assert_eq!(
        store_offsets, expected,
        "tag store + payload stores must land at the pool offsets:\n{clif}"
    );
    assert!(
        clif.contains("iconst.i32 1"),
        "tag store must write the Rectangle discriminant:\n{clif}"
    );
}

/// (b) `EnumEq` lowers to an i32 tag compare (`icmp eq` on the loaded
/// tags) plus a branch — the payload compares live behind the
/// same-tag arm, never reading an inactive variant's padding.
#[test]
fn enum_eq_lowers_to_tag_compare_and_branch() {
    let clif = clif_of(
        "#[derive(Eq)] enum Color:\n\tRed\n\tGreen\n\nfn main():\n\tc = Color.Red\n\tprint(c == Color.Green)\n",
    );
    assert!(
        clif.contains("load.i32"),
        "enum equality must load the i32 tags:\n{clif}"
    );
    assert!(
        clif.contains("icmp eq"),
        "enum equality must compare tags with icmp eq:\n{clif}"
    );
    assert!(
        clif.contains("brif"),
        "enum equality must branch on the tag comparison:\n{clif}"
    );
}

/// (c) Debug repr of a unit value: `print(Color.Red)` renders
/// `Color.Red` — the enum name, a `.` separator, and the active
/// variant's name are pushed as three separate .rodata pieces (the
/// exact assembled output is pinned by the end-to-end run; here the
/// object must carry all three blobs).
#[test]
fn debug_repr_of_unit_enum_value_pushes_name_dot_variant() {
    let obj =
        object_bytes("enum Color:\n\tRed\n\tGreen\n\tBlue\n\nfn main():\n\tprint(Color.Red)\n");
    for needle in [b"Color".as_slice(), b".", b"Red"] {
        assert!(
            obj.windows(needle.len()).any(|w| w == needle),
            "object must contain {needle:?} for the unit Debug repr"
        );
    }
    let clif = clif_of("enum Color:\n\tRed\n\tGreen\n\tBlue\n\nfn main():\n\tprint(Color.Red)\n");
    assert!(
        clif.contains("load.i32"),
        "enum Debug repr must dispatch on the loaded i32 tag:\n{clif}"
    );
}

/// `writes_out_slot` must reject every codegen-inlined builtin (their
/// `eval_inst_fat_slot` arm ignores `out_slot`) and accept real
/// slot-out producers. A regression here either fails loudly (inlined
/// builtin handed a home slot → compile error) or silently forgoes the
/// home (non-inlined builtin excluded).
#[test]
fn writes_out_slot_matches_codegen_inlined_builtins() {
    let span = || ryo_core::span::Span::EMPTY;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let name = pool.intern_str("f");
    let mut builder = TirBuilder::new(name, Vec::new(), str_ty, span());

    let mut inlined_calls = Vec::new();
    for &inlined in CODEGEN_INLINED_BUILTINS {
        let builtin = pool.intern_str(inlined);
        let arg = builder.bool_const(true, bool_ty, span());
        inlined_calls.push((
            inlined,
            builder.builtin_call(builtin, &[arg], &[ParamMode::Borrow], str_ty, span()),
        ));
    }
    let int_to_str = pool.intern_str("int_to_str");
    let arg = builder.int_const(1, pool.int(), span());
    let producer_call =
        builder.builtin_call(int_to_str, &[arg], &[ParamMode::Borrow], str_ty, span());
    let tir = builder.finish(&[]);

    for (inlined, call) in inlined_calls {
        assert!(
            !structs::writes_out_slot(&tir, &pool, call),
            "inlined builtin {inlined} must not be treated as a slot-out producer"
        );
    }
    assert!(structs::writes_out_slot(&tir, &pool, producer_call));
}

#[test]
fn value_repr_scalar_roundtrip() {
    let v = ClifValue::from_u32(1);
    let repr = ValueRepr::Scalar(v);
    assert_eq!(repr.expect_scalar(), v);
}

#[test]
fn value_repr_str_fields() {
    let repr = ValueRepr::Str {
        ptr: ClifValue::from_u32(1),
        len: ClifValue::from_u32(2),
        cap: ClifValue::from_u32(3),
    };
    match repr {
        ValueRepr::Str { ptr, len, cap } => {
            assert_ne!(ptr, len);
            assert_ne!(len, cap);
        }
        _ => panic!("expected Str"),
    }
}

#[test]
#[should_panic(expected = "expected Scalar, got Str")]
fn value_repr_expect_scalar_panics_on_str() {
    let repr = ValueRepr::Str {
        ptr: ClifValue::from_u32(1),
        len: ClifValue::from_u32(2),
        cap: ClifValue::from_u32(3),
    };
    repr.expect_scalar();
}

#[test]
fn backend_rejects_same_shape_artifacts_from_another_body() {
    let source = "fn main():\n\ts = \"heap_012345678901234567890123456789\" + \"!\"\n\tprint(s)\n";
    let (tirs, flows, context, cleanup) = analyze(source);
    let pool = context.pool();
    let (other_tirs, other_flows, _, other_cleanup) = analyze(source);
    let mut codegen = Codegen::new_jit().expect("JIT");
    assert!(
        codegen
            .compile(&tirs, &other_flows, pool, &cleanup, false)
            .is_err()
    );
    assert!(
        codegen
            .compile(&other_tirs, &flows, pool, &cleanup, false)
            .is_err()
    );
    assert!(
        codegen
            .compile(&tirs, &flows, pool, &other_cleanup, false)
            .is_err()
    );
}

#[test]
fn backend_rejects_unresolved_cleanup_before_emission() {
    let (tirs, flows, context, mut cleanup) =
        analyze("fn main():\n\ts = \"x\" + \"y\"\n\tprint(s)\n");
    let pool = context.pool();
    cleanup
        .function_mut(tirs[0].decl)
        .expect("function cleanup artifact")
        .drops[0]
        .position = ryo_core::flow::DropPosition::BlockStart {
        block: ryo_core::flow::BlockId(u32::MAX),
    };
    let mut codegen = Codegen::new_jit().expect("JIT");
    let error = codegen
        .compile(&tirs, &flows, pool, &cleanup, false)
        .expect_err("bad position");
    assert!(
        error.contains("cleanup changed after publication"),
        "{error}"
    );
}

#[test]
fn flow_inspection_uses_stable_arenas_and_resolved_storage() {
    let src = include_str!("../../../ryo/tests/fixtures/shadowed_heap_reassignment.ryo");
    let (tirs, flows, context, cleanup) = analyze(src);
    let pool = context.pool();
    let first = flows[0]
        .dump(
            &tirs[0],
            cleanup
                .function(tirs[0].decl)
                .expect("function cleanup artifact"),
            pool,
        )
        .expect("dump");
    let (tirs, flows, context, cleanup) = analyze(src);
    let pool = context.pool();
    let second = flows[0]
        .dump(
            &tirs[0],
            cleanup
                .function(tirs[0].decl)
                .expect("function cleanup artifact"),
            pool,
        )
        .expect("dump");
    assert_eq!(first, second);
    assert!(first.contains("place") && first.contains("release") && first.contains("Resolved"));
    assert!(first.contains(if cfg!(debug_assertions) {
        "validation: complete"
    } else {
        "validation: not run"
    }));
}

#[test]
fn backend_rejects_incomplete_and_skipped_validation() {
    let (tirs, flows, context, mut cleanup) = analyze("fn main():\n\tprint(1)\n");
    let pool = context.pool();
    for summary in [
        ryo_core::ownership::ValidationSummary::default(),
        ryo_core::ownership::ValidationSummary {
            required_checks_ran: true,
            positions_not_proved: 1,
            ..Default::default()
        },
    ] {
        cleanup
            .function_mut(tirs[0].decl)
            .expect("function cleanup artifact")
            .validation = Some(summary);
        let mut codegen = Codegen::new_jit().expect("JIT");
        assert!(
            codegen
                .compile(&tirs, &flows, pool, &cleanup, false)
                .is_err()
        );
    }
}

#[test]
fn backend_rejects_validation_mutated_after_publication() {
    let (tirs, flows, context, mut cleanup) = analyze("fn main():\n\tprint(1)\n");
    let pool = context.pool();
    cleanup
        .function_mut(tirs[0].decl)
        .expect("function cleanup artifact")
        .validation = Some(ryo_core::ownership::ValidationSummary {
        required_checks_ran: true,
        ..Default::default()
    });
    let mut codegen = Codegen::new_jit().expect("JIT");
    let error = codegen
        .compile(&tirs, &flows, pool, &cleanup, false)
        .expect_err("forged validation must be rejected");
    assert!(
        error.contains("cleanup changed after publication"),
        "{error}"
    );
}

#[test]
fn cleanup_executes_without_optional_optimizations() {
    for source in [
        include_str!("../../../ryo/tests/fixtures/shadowed_heap_reassignment.ryo"),
        include_str!("../../../ryo/tests/fixtures/same_parameter_promotions.ryo"),
        include_str!("../../../ryo/tests/fixtures/nested_heap_shadows.ryo"),
        include_str!("../../../ryo/tests/fixtures/nested_heap_byte_shadows.ryo"),
        "fn main():\n\tmut s = \"heap_012345678901234567890123456789\" + \"!\"\n\ts = s + \"?\"\n\tassert(s == \"heap_012345678901234567890123456789!?\", \"concat without reuse\")\n",
    ] {
        let (tirs, flows, context, _) = analyze(source);
        let pool = context.pool();
        let cleanup = ryo_frontend::ownership::check_without_optimizations(
            &tirs,
            &flows,
            pool,
            &mut ryo_core::diag::DiagSink::new(),
        )
        .expect("unoptimized cleanup");
        let mut jit = Codegen::new_jit_with_optimizations(false).expect("JIT");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &cleanup, false)
            .expect("unoptimized emission");
        assert_eq!(jit.execute(main, &[]).expect("execution"), 0);
        let mut aot = Codegen::new_aot_with_optimizations(Triple::host(), false).expect("AOT");
        aot.compile(&tirs, &flows, pool, &cleanup, false)
            .expect("unoptimized object");
        assert!(!aot.finish().expect("object bytes").is_empty());
    }
}

#[test]
fn split_releases_preserve_promotion_and_inline_indices() {
    let src = "fn finish(choice: bool, text: str):\n\tsource = int_to_str(0) + \" shared heap payload that needs cleanup\"\n\tmatch choice:\n\t\ttrue:\n\t\t\tx = source\n\t\t\tprint(x)\n\t\tfalse:\n\t\t\ty = source\n\t\t\tprint(y)\n\tview = text[0:1]\n\tprint(view)\n\tprint(int_to_str(42))\n\nfn main():\n\tfinish(true, \"abc\")\n\tfinish(false, \"abc\")\n";
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let finish = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let tir = &tirs[finish];
    let flow = &flows[finish];
    let cleanup = sidecar.function(tir.decl).expect("finish cleanup");
    assert!(
        !cleanup.promotion_frees.is_empty(),
        "the view base must schedule promotion cleanup: {cleanup:?}"
    );
    let source = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
        .map(ryo_core::flow::ValueId::from_tir)
        .expect("shared producer declaration");
    let split_drop = cleanup
        .drops
        .iter()
        .position(|drop| drop.target == source)
        .expect("one logical shared-generation release");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("split cleanup plan");
    assert_eq!(
        plan.releases_for(split_drop).count(),
        2,
        "the fixture must model two path-local releases of one logical drop: {:?}",
        plan.releases
    );
    let split_positions: Vec<_> = plan
        .releases_for(split_drop)
        .map(|release| release.position)
        .collect();
    assert_ne!(
        split_positions[0], split_positions[1],
        "the shared producer must be released on mutually exclusive paths"
    );
    let split_indices: Vec<usize> = plan
        .releases
        .iter()
        .enumerate()
        .filter(|(_, release)| release.drop == split_drop)
        .map(|(index, _)| index)
        .collect();
    let inline_index = plan
        .releases
        .iter()
        .enumerate()
        .find_map(|(index, release)| {
            let target = cleanup.drops[release.drop].target;
            (!target.is_param()
                && tir.inst(target.source()).tag == ryo_core::tir::TirTag::Call
                && pool.str(tir.call_view(target.source()).name) == "int_to_str")
                .then_some(index)
        })
        .expect("later provably-inline release");
    let (fat_mutated, view_base_insts) =
        Codegen::<cranelift_jit::JITModule>::build_fat_mutation_tables(tir, flow, pool);
    let DropFireMap(before, after, payload, terminator, edges, block_starts, freed_at) =
        Codegen::<cranelift_jit::JITModule>::build_drop_fire_map(
            tir,
            flow,
            pool,
            &fat_mutated,
            &view_base_insts,
            &plan,
            true,
            cleanup,
        );
    assert!(
        split_indices.iter().all(|&index| !freed_at[index]),
        "both heap releases must remain pending: {freed_at:?}"
    );
    assert!(
        freed_at[inline_index],
        "the later inline release must be elided independently: {freed_at:?}"
    );
    let mut combined: Vec<usize> = before
        .into_iter()
        .flatten()
        .chain(after.into_iter().flatten())
        .chain(payload.into_iter().flatten())
        .chain(terminator.into_values().flatten())
        .chain(edges.into_values().flatten())
        .chain(block_starts.into_values().flatten())
        .collect();
    combined.sort_unstable();
    assert_eq!(
        combined,
        (0..plan.releases.len() + cleanup.promotion_frees.len()).collect::<Vec<_>>(),
        "regular and promotion entries must each occupy one combined-index bucket"
    );
    assert!(
        cleanup.consumed_concat_lhs.iter().all(Option::is_none),
        "the initialization-only concat must not record allocation reuse: {:?}",
        cleanup.consumed_concat_lhs
    );

    for optimized in [true, false] {
        let mut jit = Codegen::new_jit_with_optimizations(optimized).expect("JIT");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &sidecar, false)
            .expect("combined-index emission");
        assert_eq!(jit.execute(main, &[]).expect("combined-index execution"), 0);
    }
}

#[test]
fn cleanup_rejects_physical_storage_of_another_binding() {
    let expected = BindingId::from_index(0);
    let wrong = BindingId::from_index(1);
    let var = Variable::from_u32(0);
    let storage = FatLocals {
        binding: Some(wrong),
        ptr: var,
        len: var,
        cap: var,
        home: None,
        home_inline: false,
    };
    assert!(
        Codegen::<cranelift_jit::JITModule>::require_fat_storage_binding(storage, expected)
            .is_err()
    );
    assert!(
        Codegen::<cranelift_jit::JITModule>::require_fat_storage_binding(storage, wrong).is_ok()
    );
}

#[test]
fn mixed_abi_emits_objects_for_supported_target_layouts() {
    let (tirs, flows, context, cleanup) = analyze(include_str!(
        "../../../ryo/tests/fixtures/mixed_call_abi.ryo"
    ));
    let pool = context.pool();
    for target in [
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "x86_64-pc-windows-gnu",
    ] {
        let mut codegen =
            Codegen::new_aot(target.parse().expect("target triple")).expect("target ISA");
        codegen
            .compile(&tirs, &flows, pool, &cleanup, false)
            .expect("target ABI emission");
        assert!(!codegen.finish().expect("object").is_empty());
    }
}

#[test]
fn backend_rejects_cross_body_binding_id() {
    let source = "fn main():\n\tvalue = 1\n\tprint(value)\n";
    let (tirs, flows, mut context, cleanup) = analyze(source);
    let (other_tirs, other_flows, _other_cleanup) = analyze_in_context(source, &mut context);
    let pool = context.pool();
    let binding = tirs[0]
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, inst)| inst.tag == TirTag::VarDecl)
        .map(|(index, _)| tirs[0].var_decl_view(TirRef::from_raw(index as u32)).id)
        .expect("source binding");
    let other_binding = other_tirs[0]
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, inst)| inst.tag == TirTag::VarDecl)
        .map(|(index, _)| {
            other_tirs[0]
                .var_decl_view(TirRef::from_raw(index as u32))
                .id
        })
        .expect("other source binding");
    assert_eq!(binding, other_binding, "body-local IDs have the same shape");
    assert_ne!(tirs[0].identity(), other_tirs[0].identity());

    let error = Codegen::new_jit()
        .expect("JIT")
        .compile(&tirs, &other_flows, pool, &cleanup, false)
        .expect_err("an in-range ID from another body must fail publication");
    assert!(
        error.contains("backend binding validation") && error.contains("different typed body"),
        "{error}"
    );
    drop(flows);
}

#[test]
fn backend_rejects_out_of_scope_binding_use() {
    let source =
        "fn main():\n\tif true:\n\t\tvalue = 1\n\t\tprint(value)\n\tvalue = 2\n\tprint(value)\n";
    let (mut tirs, flows, context, cleanup) = analyze(source);
    let pool = context.pool();
    let declarations: Vec<_> = tirs[0]
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, inst)| inst.tag == TirTag::VarDecl)
        .map(|(index, _)| tirs[0].var_decl_view(TirRef::from_raw(index as u32)).id)
        .collect();
    assert_eq!(declarations.len(), 2);
    assert_ne!(declarations[0], declarations[1]);
    assert_eq!(
        tirs[0].binding_name(declarations[0]),
        tirs[0].binding_name(declarations[1]),
        "source spelling must not distinguish the fixture bindings"
    );
    let outer_read = tirs[0]
        .instructions
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, inst)| match inst.data {
            TirData::Var(id) if id == declarations[1] => Some(index),
            _ => None,
        })
        .expect("outer binding read");
    tirs[0].instructions[outer_read].data = TirData::Var(declarations[0]);

    let error = Codegen::new_jit()
        .expect("JIT")
        .compile(&tirs, &flows, pool, &cleanup, false)
        .expect_err("an out-of-scope binding must fail before emission");
    assert!(
        error.contains("backend binding validation") && error.contains("outside binding scope"),
        "{error}"
    );
}

#[test]
fn match_arm_indented_locals_use_the_arm_structural_scope() {
    assert_jit_succeeds(
        "struct Msg:\n\ttext: str\n\nenum Note:\n\tInfo(Msg)\n\tBlank\n\nfn main():\n\tn = Note.Info(Msg{text=\"hello\"})\n\tmatch n:\n\t\tNote.Info(msg):\n\t\t\tx = 1\n\t\t\tprint(msg.text)\n\t\t\tprint(x)\n\t\tNote.Blank:\n\t\t\tprint(0)\n",
    );
}

#[test]
fn backend_and_flow_reject_foreign_pool_before_match_payload_inspection() {
    let source = "struct Msg:\n\ttext: str\n\nenum Note:\n\tInfo(Msg)\n\tBlank\n\nfn main():\n\tn = Note.Info(Msg{text=\"hello\"})\n\tmatch n:\n\t\tNote.Info(m): print(m.text)\n\t\tNote.Blank: print(\"\")\n";
    let (tirs, flows, _pool, cleanup) = analyze(source);
    assert!(
        flows[0]
            .places
            .iter()
            .any(|place| matches!(place, ryo_core::flow::Place::Token { .. })),
        "fixture must contain a non-Copy match payload token"
    );
    let foreign = InternPool::new();

    let error = Codegen::new_jit()
        .expect("JIT")
        .compile(&tirs, &flows, &foreign, &cleanup, false)
        .expect_err("a foreign pool must be rejected before backend emission");
    assert!(
        error.contains("different type and layout context"),
        "{error}"
    );

    let error = ryo_core::flow::Flow::try_build(&tirs[0], &foreign)
        .expect_err("Flow construction must reject a foreign pool");
    assert!(
        error.contains("different type and layout context"),
        "{error}"
    );
}

#[test]
fn backend_rejects_edits_to_cloned_body_and_execution_arenas() {
    let (tirs, flows, context, cleanup) = analyze("fn main():\n\tprint(1)\n");
    let pool = context.pool();
    let mut changed_tirs = tirs.clone();
    let instruction = changed_tirs[0]
        .instructions
        .iter_mut()
        .find(|inst| inst.tag == TirTag::IntConst)
        .expect("integer");
    instruction.data = TirData::Int(2);
    let mut codegen = Codegen::new_jit().expect("JIT");
    assert!(
        codegen
            .compile(&changed_tirs, &flows, pool, &cleanup, false)
            .is_err()
    );
    let mut changed_flows = flows.clone();
    changed_flows[0].blocks[0].unreachable = true;
    assert!(
        codegen
            .compile(&tirs, &changed_flows, pool, &cleanup, false)
            .is_err()
    );
    assert!(
        codegen
            .compile(&tirs, &flows, &InternPool::new(), &cleanup, false)
            .is_err()
    );
}

fn assert_jit_succeeds(src: &str) {
    let (tirs, flows, context, cleanup) = analyze(src);
    let pool = context.pool();
    let mut codegen = Codegen::new_jit().expect("JIT");
    let (main, _) = codegen
        .compile(&tirs, &flows, pool, &cleanup, false)
        .expect("emission");
    assert_eq!(codegen.execute(main, &[]).expect("execution"), 0);
}

fn clif_block_count(clif: &str) -> usize {
    clif.lines()
        .filter(|line| line.starts_with("block"))
        .count()
}

fn clif_function<'a>(clif: &'a str, header: &str) -> &'a str {
    let start = clif
        .find(header)
        .unwrap_or_else(|| panic!("missing function header {header}: {clif}"));
    clif[start..]
        .split("\nfunction ")
        .next()
        .expect("selected function body")
}

fn clif_block_containing(clif: &str, needle: &str) -> String {
    let position = clif
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle:?}: {clif}"));
    let suffix = clif[..position]
        .rsplit_once("\nblock")
        .unwrap_or_else(|| panic!("{needle:?} is not inside a block: {clif}"))
        .1;
    let label = suffix.split(':').next().expect("block label");
    format!("block{label}")
}

fn clif_block_body<'a>(clif: &'a str, label: &str) -> &'a str {
    let marker = format!("\n{label}:\n");
    clif.split(&marker)
        .nth(1)
        .unwrap_or_else(|| panic!("missing {label}: {clif}"))
        .split("\nblock")
        .next()
        .expect("block body")
        .split("\n}")
        .next()
        .expect("block body before function end")
}

fn clif_br_table_targets(dispatch: &str) -> Vec<&str> {
    let start = dispatch.find('[').expect("br_table target list") + 1;
    let end = dispatch[start..]
        .find(']')
        .map(|offset| start + offset)
        .expect("closed br_table target list");
    dispatch[start..end].split(", ").collect()
}

fn clif_jump_target(body: &str) -> &str {
    body.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("jump "))
        .and_then(|targets| targets.split_whitespace().next())
        .expect("block jump target")
}

#[test]
fn unreachable_continuations_are_not_emitted() {
    let clif = clif_of("fn main():\n\treturn\n\tprint(\"unreachable-marker\")\n");
    let without_dead_code = clif_of("fn main():\n\treturn\n");
    assert_eq!(
        clif_block_count(&clif),
        clif_block_count(&without_dead_code),
        "dead continuation reached code generation: {clif}"
    );
}

#[test]
fn coalescing_keeps_diverging_sibling_before_owned_match_join() {
    let src = "enum Opt:\n\tSome(str)\n\tNone\nfn returning(flag: bool) -> str:\n\tpad = \"0123456789012345678901234567890123456789\"\n\to = Opt.Some(pad + \"!\")\n\tresult = match flag:\n\t\ttrue: match o:\n\t\t\tSome(v): v\n\t\t\tNone: \"none\"\n\t\tfalse: return \"early\"\n\treturn result\nfn main():\n\tprint(returning(true))\n\tprint(returning(false))\n";
    let clif = clif_of(src);
    assert_eq!(clif_block_count(&clif), 18, "{clif}");
    assert_jit_succeeds(src);
}

#[test]
fn enum_copy_skips_fieldless_variant_blocks() {
    let src = "enum Choice:\n\tA(int)\n\tB\nfn choose(x: Choice) -> Choice:\n\treturn x\nfn main():\n\tvalue = choose(Choice.A(1))\n\tmatch value:\n\t\tChoice.A(payload):\n\t\t\tassert(payload == 1, \"returned payload\")\n\t\tChoice.B:\n\t\t\tassert(false, \"returned variant\")\n";
    let clif = clif_of(src);
    let choose = clif_function(&clif, "function u0:0(i64 sret, i64)");
    let dispatch = choose
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("br_table"))
        .expect("enum copy dispatch");
    let targets = clif_br_table_targets(dispatch);
    let return_block = clif_block_containing(choose, "\n    return");
    assert_eq!(targets.len(), 2, "two enum variants: {choose}");
    assert_eq!(
        targets[1], return_block,
        "fieldless variant should route directly to the return merge: {choose}"
    );
    assert_jit_succeeds(src);
}

#[test]
fn copy_only_enum_drop_emits_no_dispatch() {
    let clif = clif_of(
        "enum Choice:\n\tA(int)\n\tB\nfn discard(value: Choice):\n\treturn\nfn main():\n\tdiscard(Choice.A(1))\n",
    );
    let discard = clif_function(&clif, "function u0:0(i64)");
    assert!(
        !discard.contains("br_table"),
        "copy-only enum drop should have no tag dispatch: {discard}"
    );
}

#[test]
fn mixed_enum_drop_routes_drop_free_variant_directly_to_merge() {
    let clif = clif_of(
        "enum Choice:\n\tA(str)\n\tB\nfn discard(move value: Choice):\n\treturn\nfn main():\n\tdiscard(Choice.B)\n",
    );
    let discard = clif_function(&clif, "function u0:0(i64)");
    let dispatch = discard
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("br_table"))
        .expect("mixed enum drop dispatch");
    let targets = clif_br_table_targets(dispatch);
    let drop_case = clif_block_containing(discard, "call fn0");
    let drop_case_body = clif_block_body(discard, &drop_case);
    let merge = clif_jump_target(drop_case_body);
    assert_eq!(
        targets,
        [drop_case.as_str(), merge],
        "both variants must reach the same post-drop continuation: {discard}"
    );
}

#[test]
fn coalesces_single_predecessor_empty_match_join_chains() {
    let src = "error E\nfn find() -> E!int:\n\treturn E\nfn main():\n\tvalue = find() catch as err:\n\t\tE: find() catch as err:\n\t\t\tE: 0\n\tassert(value == 0, \"nested match result\")\n";
    let clif = clif_of(src);
    assert_eq!(
        clif_block_count(&clif),
        30,
        "empty join chains and enum dispatch trampolines should not allocate blocks: {clif}"
    );
    assert_jit_succeeds(src);
}

#[test]
fn coalesced_empty_edge_with_cleanup_stays_forward() {
    let src = "error E\nfn find() -> E!int:\n\treturn E\nfn main():\n\towned = \"heap payload that needs cleanup\" + \"!\"\n\tprint(owned)\n\tvalue = find() catch as err:\n\t\tE: find() catch as err:\n\t\t\tE: 0\n\tassert(value == 0, \"nested match result\")\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    let main = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "main")
        .expect("main body");
    let tir = &tirs[main];
    let flow = &flows[main];
    let declaration = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
        .expect("owned declaration");
    let home = flow
        .local_of_decl(ryo_core::flow::ValueId::from_tir(declaration))
        .expect("owned home");
    let (from, to) = flow
        .forward_order()
        .find_map(|from| {
            if !flow.block_steps(from).is_empty() {
                return None;
            }
            let ryo_core::flow::Terminator::Goto { target } = *flow.term(from) else {
                return None;
            };
            (flow.predecessors(target).len() == 1).then_some((from, target))
        })
        .expect("an empty single-predecessor edge");
    let cleanup = sidecar.function_mut(tir.decl).expect("main cleanup");
    cleanup.drops.clear();
    cleanup.drops.push(ryo_core::flow::DropOp {
        position: ryo_core::flow::DropPosition::AfterEdge { from, to },
        target: ryo_core::flow::ValueId::from_tir(declaration),
        binding: Some(home),
        span: ryo_core::span::Span::EMPTY,
    });
    cleanup.seal();
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(
        flow,
        sidecar.function(tir.decl).expect("main cleanup"),
        pool,
    )
    .expect("coalesced edge cleanup plan");
    assert_eq!(plan.releases.len(), 1, "{:?}", plan.releases);
    assert_eq!(
        plan.releases[0].position,
        ryo_core::flow::DropPosition::AfterEdge { from, to }
    );

    let mut codegen = Codegen::new_jit().expect("JIT");
    codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("edge cleanup must produce a valid forward CFG");
    let mut codegen = Codegen::new_jit().expect("execution JIT");
    let (main, _) = codegen
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect("edge cleanup execution emission");
    assert_eq!(codegen.execute(main, &[]).expect("execution"), 0);
}

#[test]
fn coalescing_preserves_short_circuit_value_joins() {
    assert_jit_succeeds(
        "fn main():\n\tassert((false and false) == false, \"and short circuit\")\n\tassert((true or true) == true, \"or short circuit\")\n\tassert(true and (match true:\n\t\ttrue: true\n\t\tfalse: false\n\t), \"and rhs value\")\n\tassert(false or (match true:\n\t\ttrue: true\n\t\tfalse: false\n\t), \"or rhs value\")\n",
    );
}

#[test]
fn after_edge_cleanup_emits_on_the_retaining_short_circuit_edge() {
    let src = "fn run(choice: bool):\n\towned = \"original heap payload that needs cleanup\" + \"!\"\n\tif choice and owned == \"other\":\n\t\tprint(\"then\")\n\tprint(\"done\")\n\nfn main():\n\trun(false)\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    let run = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "run")
        .expect("run body");
    let tir = &tirs[run];
    let flow = &flows[run];
    let declaration = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
        .expect("owned declaration");
    let producer = tir.var_decl_view(declaration).initializer;
    let condition = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::BoolAnd)
        .expect("short-circuit condition");
    let rhs = match tir.inst(condition).data {
        ryo_core::tir::TirData::BinOp { rhs, .. } => rhs,
        _ => unreachable!("BoolAnd carries binary operands"),
    };
    let home = flow
        .local_of_decl(ryo_core::flow::ValueId::from_tir(declaration))
        .expect("owned home");
    let join = flow.step_block_of(condition).expect("short-circuit join");
    let cleanup = sidecar.function_mut(tir.decl).expect("run cleanup");
    cleanup.drops.clear();
    cleanup.drops.push(ryo_core::flow::DropOp {
        position: ryo_core::flow::DropPosition::BlockStart { block: join },
        target: ryo_core::flow::ValueId::from_tir(declaration),
        binding: Some(home),
        span: ryo_core::span::Span::EMPTY,
    });
    cleanup
        .transfers
        .push(ryo_core::ownership::StorageTransfer {
            source: home,
            target: ryo_core::flow::ValueId::from_tir(producer),
            site: ryo_core::flow::ValueId::from_tir(rhs),
        });
    cleanup.seal();
    let cleanup = sidecar.function(tir.decl).expect("run cleanup");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("edge cleanup plan");
    let edge = plan
        .releases
        .iter()
        .find_map(|release| match release.position {
            ryo_core::flow::DropPosition::AfterEdge { from, to } => Some((from, to)),
            _ => None,
        })
        .expect("one retaining edge release");
    assert_eq!(edge.1, join);
    assert!(
        flow.successors(edge.0).len() > 1,
        "the release must be isolated from a branching predecessor's other edge: {:?}",
        flow.successors(edge.0)
    );

    for optimized in [true, false] {
        let mut jit = Codegen::new_jit_with_optimizations(optimized).expect("JIT");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &sidecar, false)
            .expect("edge-block emission");
        assert_eq!(jit.execute(main, &[]).expect("edge-block execution"), 0);
    }
}

#[test]
fn after_edge_parameter_cleanup_forwards_only_the_explicit_bool() {
    let src = "fn run(choice: bool, move owned: str) -> bool:\n\treturn choice and choice\n\nfn main():\n\tassert(run(false, \"heap payload that needs cleanup\" + \"!\") == false, \"short circuit\")\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    let run = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "run")
        .expect("run body");
    let tir = &tirs[run];
    let flow = &flows[run];
    let condition = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::BoolAnd)
        .expect("short-circuit condition");
    let join = flow.step_block_of(condition).expect("short-circuit join");
    let from = flow
        .predecessors(join)
        .iter()
        .copied()
        .find(|&block| flow.successors(block).len() > 1)
        .expect("branching short-circuit predecessor");
    let home = flow
        .resolve(BindingId::from_index(1))
        .expect("owning parameter home");
    let cleanup = sidecar.function_mut(tir.decl).expect("run cleanup");
    cleanup.drops.clear();
    cleanup.drops.push(ryo_core::flow::DropOp {
        position: ryo_core::flow::DropPosition::AfterEdge { from, to: join },
        target: ryo_core::flow::ValueId::param(1),
        binding: Some(home),
        span: ryo_core::span::Span::EMPTY,
    });
    cleanup.seal();
    let cleanup = sidecar.function(tir.decl).expect("run cleanup");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("explicit edge cleanup plan");
    assert_eq!(plan.releases.len(), 1, "{:?}", plan.releases);
    assert_eq!(
        plan.releases[0].position,
        ryo_core::flow::DropPosition::AfterEdge { from, to: join }
    );

    for optimized in [true, false] {
        let mut jit = Codegen::new_jit_with_optimizations(optimized).expect("JIT");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &sidecar, false)
            .expect("edge cleanup must preserve the explicit Boolean argument count");
        assert_eq!(jit.execute(main, &[]).expect("execution"), 0);
    }
}

#[test]
fn after_edge_or_with_later_local_read_keeps_explicit_param_count() {
    let src = "fn consume(move value: str) -> bool:\n\treturn true\n\nfn run(choice: bool, other: str) -> bool:\n\towned = \"owned heap payload that needs cleanup\" + \"!\"\n\tresult = choice or consume(owned)\n\tprint(other)\n\treturn result\n\nfn main():\n\tassert(run(true, \"retained other\" + \"!\"), \"retained path\")\n\tassert(run(false, \"transferred other\" + \"!\"), \"transferred path\")\n";
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let run = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "run")
        .expect("run body");
    let cleanup = sidecar.function(tirs[run].decl).expect("run cleanup");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flows[run], cleanup, pool)
        .expect("OR cleanup plan");
    assert!(
        plan.releases.iter().any(|release| {
            matches!(
                release.position,
                ryo_core::flow::DropPosition::AfterEdge { .. }
            )
        }),
        "the natural OR must produce a retained-edge release: {:?}",
        plan.releases
    );
    for optimized in [true, false] {
        let mut jit = Codegen::new_jit_with_optimizations(optimized).expect("JIT");
        let (main, _) = jit
            .compile(&tirs, &flows, pool, &sidecar, false)
            .expect("CLIF must verify with only the explicit Boolean parameter");
        assert_eq!(jit.execute(main, &[]).expect("execution"), 0);
    }
}

#[test]
fn after_edge_buckets_do_not_dedup_distinct_paths() {
    let src = "fn run(choice: bool):\n\towned = \"original heap payload that needs cleanup\" + \"!\"\n\tif choice:\n\t\t0\n\telse:\n\t\t0\n\nfn main():\n\trun(false)\n\trun(true)\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = &flows[0];
    let declaration = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
        .expect("owned declaration");
    let if_stmt = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::IfStmt)
        .expect("if statement");
    let home = flow
        .local_of_decl(ryo_core::flow::ValueId::from_tir(declaration))
        .expect("owned home");
    let from = flow.term_block_of(if_stmt).expect("if branch");
    let successors = flow.successors(from).to_vec();
    assert_eq!(successors.len(), 2, "{successors:?}");
    let cleanup = sidecar.function_mut(tir.decl).expect("run cleanup");
    cleanup.drops.clear();
    for to in successors {
        cleanup.drops.push(ryo_core::flow::DropOp {
            position: ryo_core::flow::DropPosition::AfterEdge { from, to },
            target: ryo_core::flow::ValueId::from_tir(declaration),
            binding: Some(home),
            span: ryo_core::span::Span::EMPTY,
        });
    }
    cleanup.seal();
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(
        flow,
        sidecar.function(tir.decl).expect("run cleanup"),
        pool,
    )
    .expect("edge cleanup plan");
    assert_eq!(plan.releases.len(), 2, "{:?}", plan.releases);

    let mut codegen = Codegen::new_jit().expect("JIT");
    let clif = codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("edge-block emission");
    let run = clif_function(&clif, "function u0:0(i8)");
    assert_eq!(
        run.matches("call fn").count(),
        3,
        "the allocation and both edge releases must be emitted: {run}"
    );
}

#[test]
fn bool_rhs_edge_fires_preterminator_and_forwards_value() {
    let src = "fn run(choice: bool) -> bool:\n\tfirst = \"first heap payload that needs cleanup\" + \"!\"\n\tsecond = \"second heap payload that needs cleanup\" + \"?\"\n\treturn choice and choice\n\nfn main():\n\tassert(run(true), \"the RHS true value must reach the boolean join\")\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = &flows[0];
    let declarations: Vec<_> = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .filter(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
        .collect();
    let [first, second] = declarations.as_slice() else {
        panic!("expected two owned declarations: {declarations:?}")
    };
    let condition = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::BoolAnd)
        .expect("short-circuit condition");
    let rhs = match tir.inst(condition).data {
        ryo_core::tir::TirData::BinOp { rhs, .. } => rhs,
        _ => unreachable!("BoolAnd carries binary operands"),
    };
    let from = flow.step_block_of(rhs).expect("rhs block");
    let to = flow.step_block_of(condition).expect("boolean join");
    assert!(matches!(
        flow.term(from),
        ryo_core::flow::Terminator::Goto { .. }
    ));
    let cleanup = sidecar.function_mut(tir.decl).expect("run cleanup");
    cleanup.drops.clear();
    for (declaration, position) in [
        (
            *first,
            ryo_core::flow::DropPosition::PreTerminator { block: from },
        ),
        (
            *second,
            ryo_core::flow::DropPosition::AfterEdge { from, to },
        ),
    ] {
        let home = flow
            .local_of_decl(ryo_core::flow::ValueId::from_tir(declaration))
            .expect("owned home");
        cleanup.drops.push(ryo_core::flow::DropOp {
            position,
            target: ryo_core::flow::ValueId::from_tir(declaration),
            binding: Some(home),
            span: ryo_core::span::Span::EMPTY,
        });
    }
    cleanup.seal();

    let mut codegen = Codegen::new_jit().expect("JIT");
    let clif = codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("rhs edge emission");
    let run = clif_function(&clif, "function u0:0(i8) -> i8");
    assert_eq!(
        run.matches("call fn").count(),
        4,
        "two allocations and two distinct edge releases must be emitted: {run}"
    );
    let mut codegen = Codegen::new_jit().expect("JIT");
    let (main, _) = codegen
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect("rhs edge execution emission");
    assert_eq!(codegen.execute(main, &[]).expect("execution"), 0);
}

#[test]
fn after_edge_switch_arms_emit_cleanup() {
    let src = "fn run(choice: bool):\n\towned = \"original heap payload that needs cleanup\" + \"!\"\n\tmatch choice:\n\t\ttrue: 0\n\t\tfalse: 0\n\nfn main():\n\trun(false)\n\trun(true)\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = &flows[0];
    let declaration = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
        .expect("owned declaration");
    let match_inst = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::Match)
        .expect("match");
    let home = flow
        .local_of_decl(ryo_core::flow::ValueId::from_tir(declaration))
        .expect("owned home");
    let from = flow.term_block_of(match_inst).expect("match switch");
    let ryo_core::flow::Terminator::Switch { arms, .. } = flow.term(from) else {
        unreachable!("match is a switch")
    };
    let targets: Vec<_> = arms
        .as_range()
        .map(|index| ryo_core::flow::BlockId(flow.extra[index]))
        .collect();
    let cleanup = sidecar.function_mut(tir.decl).expect("run cleanup");
    cleanup.drops.clear();
    for to in targets {
        cleanup.drops.push(ryo_core::flow::DropOp {
            position: ryo_core::flow::DropPosition::AfterEdge { from, to },
            target: ryo_core::flow::ValueId::from_tir(declaration),
            binding: Some(home),
            span: ryo_core::span::Span::EMPTY,
        });
    }
    cleanup.seal();

    let mut codegen = Codegen::new_jit().expect("JIT");
    let clif = codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("switch edge emission");
    let run = clif_function(&clif, "function u0:0(i8)");
    assert_eq!(
        run.matches("call fn").count(),
        3,
        "the allocation and both switch-arm releases must be emitted: {run}"
    );
}

#[test]
fn after_edge_loop_entries_emit_cleanup() {
    let src = "fn run_while(choice: bool):\n\towned = \"original heap payload that needs cleanup\" + \"!\"\n\twhile choice:\n\t\t0\n\nfn run_for(choice: bool):\n\towned = \"original heap payload that needs cleanup\" + \"!\"\n\tfor i in range(0, 0):\n\t\t0\n\nfn main():\n\trun_while(false)\n\trun_for(false)\n";
    let (tirs, flows, context, mut sidecar) = analyze(src);
    let pool = context.pool();
    for index in 0..2 {
        let tir = &tirs[index];
        let flow = &flows[index];
        let declaration = (1..tir.instructions.len() as u32)
            .map(ryo_core::tir::TirRef::from_raw)
            .find(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::VarDecl)
            .expect("owned declaration");
        let home = flow
            .local_of_decl(ryo_core::flow::ValueId::from_tir(declaration))
            .expect("owned home");
        let (from, to) = flow
            .terms
            .iter()
            .enumerate()
            .find_map(|(block, term)| match *term {
                ryo_core::flow::Terminator::While { header, .. }
                | ryo_core::flow::Terminator::For { header, .. } => {
                    Some((ryo_core::flow::BlockId(block as u32), header))
                }
                _ => None,
            })
            .expect("loop entry");
        let cleanup = sidecar.function_mut(tir.decl).expect("loop cleanup");
        cleanup.drops.clear();
        cleanup.drops.push(ryo_core::flow::DropOp {
            position: ryo_core::flow::DropPosition::AfterEdge { from, to },
            target: ryo_core::flow::ValueId::from_tir(declaration),
            binding: Some(home),
            span: ryo_core::span::Span::EMPTY,
        });
        cleanup.seal();
    }

    let mut codegen = Codegen::new_jit().expect("JIT");
    let clif = codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("loop edge emission");
    let bodies: Vec<_> = clif
        .split("function u0:0(i8)")
        .skip(1)
        .map(|body| body.split("\nfunction ").next().expect("function body"))
        .collect();
    assert_eq!(bodies.len(), 2, "{clif}");
    for run in bodies {
        assert_eq!(
            run.matches("call fn").count(),
            2,
            "the allocation and loop-entry release must be emitted: {run}"
        );
    }
}

#[test]
fn tail_recursive_after_edge_cleanup_does_not_block_return_call() {
    let src = "fn take(move value: str):\n\tprint(value)\n\nfn count(n: int) -> int:\n\tmut source = \"recursive heap payload that needs cleanup\" + \"!\"\n\tif n == 0:\n\t\treturn 0\n\tmatch n:\n\t\t1:\n\t\t\tx = source\n\t\t\tprint(x)\n\t\t_:\n\t\t\ty = source\n\t\t\tprint(y)\n\treturn count(n - 1)\n\nfn main():\n\tprint(count(2))\n";
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let count = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "count")
        .expect("count body");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(
        &flows[count],
        sidecar.function(tirs[count].decl).expect("count cleanup"),
        pool,
    )
    .expect("count cleanup plan");
    assert!(
        plan.releases.iter().any(|release| {
            matches!(
                release.position,
                ryo_core::flow::DropPosition::AfterEdge { .. }
            )
        }),
        "the natural recursive source must produce edge cleanup: {:?}",
        plan.releases
    );
    let clif = clif_of(src);
    let count = clif_function(&clif, "function u0:0(i64) -> i64");
    assert!(
        count.contains("return_call"),
        "an unreachable sibling edge must not block the recursive tail call: {count}"
    );
}

#[test]
fn coalescing_preserves_owned_match_cleanup_positions() {
    assert_jit_succeeds(
        "enum Opt:\n\tSome(str)\n\tNone\nfn main():\n\tpad = \"0123456789012345678901234567890123456789\"\n\to = Opt.Some(pad + \"!\")\n\tx = match true:\n\t\ttrue: match o:\n\t\t\tSome(v): v\n\t\t\tNone: \"none\"\n\t\tfalse: \"other\"\n\tassert(x == pad + \"!\", \"moved match result\")\n\to2 = Opt.Some(pad + \"?\")\n\ty = match true:\n\t\ttrue: match o2:\n\t\t\tSome(_): \"selected\"\n\t\t\tNone: \"none\"\n\t\tfalse: \"other\"\n\tassert(y == \"selected\", \"arm payload drop\")\n",
    );
}

#[test]
fn deep_abi_compatible_struct_arguments_use_bounded_emission() {
    const CHILD: &str = "RYO_DEEP_STRUCT_COPY_CHILD";
    const COMPLETED: &str = "deep ABI-compatible argument emission completed";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("codegen::tests::deep_abi_compatible_struct_arguments_use_bounded_emission")
            .arg("--exact")
            .arg("--nocapture")
            .env(CHILD, "1")
            .output()
            .expect("run deep-copy child");
        assert!(
            output.status.success(),
            "deep-copy child failed: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(COMPLETED),
            "deep-copy child did not run the regression: {output:?}"
        );
        return;
    }

    let mut pool = InternPool::new();
    let error_name = pool.intern_str("A");
    let member = pool.declare_error(ryo_core::declaration::DeclId::synthetic(0), error_name);
    pool.define_error(
        member,
        ryo_core::types::EnumVariantDef {
            name: error_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let family = pool.error_family(ryo_core::declaration::DeclId::synthetic(10), &[member]);
    let field = pool.intern_str("value");
    let mut source = family;
    let mut target = member;
    for _ in 0..10_000 {
        source = pool.anon_struct(&[(field, source)]);
        target = pool.anon_struct(&[(field, target)]);
    }
    let span = ryo_core::span::Span::EMPTY;
    let callee_name = pool.intern_str("identity");
    let param_name = pool.intern_str("value");
    let callee_decl = ryo_core::declaration::DeclId::synthetic(20);
    let mut callee_builder = TirBuilder::new(
        callee_name,
        vec![ryo_core::tir::TirParam::new(
            BindingId::from_index(0),
            param_name,
            target,
            ParamMode::Move,
            span,
        )],
        target,
        span,
    )
    .with_layout_context(&pool)
    .with_decl(callee_decl);
    let callee_read = callee_builder.var(BindingId::from_index(0), target, span);
    let callee_return = callee_builder.unary(TirTag::Return, pool.void(), callee_read, span);
    let callee = callee_builder.finish(&[callee_return]);

    let caller_name = pool.intern_str("caller");
    let caller_decl = ryo_core::declaration::DeclId::synthetic(21);
    let mut caller_builder = TirBuilder::new(
        caller_name,
        vec![ryo_core::tir::TirParam::new(
            BindingId::from_index(0),
            param_name,
            source,
            ParamMode::Move,
            span,
        )],
        target,
        span,
    )
    .with_layout_context(&pool)
    .with_decl(caller_decl);
    let caller_read = caller_builder.var(BindingId::from_index(0), source, span);
    let call = caller_builder.call(
        callee_decl,
        callee_name,
        &[caller_read],
        &[ParamMode::Move],
        target,
        span,
    );
    let caller_return = caller_builder.unary(TirTag::Return, pool.void(), call, span);
    let caller = caller_builder.finish(&[caller_return]);
    let tirs = vec![callee, caller];
    let flows = tirs
        .iter()
        .map(|tir| ryo_core::flow::Flow::build(tir, &pool))
        .collect::<Vec<_>>();
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = ryo_frontend::ownership::check(&tirs, &flows, &pool, &mut sink);
    assert!(!sink.has_errors(), "{sink:?}");

    Codegen::new_jit()
        .expect("JIT")
        .compile_and_dump_ir(&tirs, &flows, &pool, &sidecar)
        .expect("deep ABI-compatible argument emission must not overflow the compiler stack");
    println!("{COMPLETED}");
}

#[test]
fn deep_alternating_aggregate_arguments_use_bounded_emission() {
    const CHILD: &str = "RYO_DEEP_ALTERNATING_COPY_CHILD";
    const COMPLETED: &str = "deep alternating aggregate emission completed";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("codegen::tests::deep_alternating_aggregate_arguments_use_bounded_emission")
            .arg("--exact")
            .arg("--nocapture")
            .env(CHILD, "1")
            .output()
            .expect("run alternating-copy child");
        assert!(
            output.status.success(),
            "alternating-copy child failed: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(COMPLETED),
            "alternating-copy child did not run the regression: {output:?}"
        );
        return;
    }

    let mut pool = InternPool::new();
    let error_name = pool.intern_str("A");
    let member = pool.declare_error(ryo_core::declaration::DeclId::synthetic(0), error_name);
    pool.define_error(
        member,
        ryo_core::types::EnumVariantDef {
            name: error_name,
            kind: ryo_core::types::VariantKind::Unit,
            fields: vec![],
        },
    );
    let family = pool.error_family(ryo_core::declaration::DeclId::synthetic(10), &[member]);
    let field = pool.intern_str("value");
    let mut source = family;
    let mut target = member;
    for index in 0..2_000 {
        if index % 2 == 0 {
            source = pool.anon_struct(&[(field, source)]);
            target = pool.anon_struct(&[(field, target)]);
        } else {
            source = pool.error_union(family, source);
            target = pool.error_union(member, target);
        }
    }
    source = pool.anon_struct(&[(field, source)]);
    target = pool.anon_struct(&[(field, target)]);
    let span = ryo_core::span::Span::EMPTY;
    let callee_name = pool.intern_str("identity");
    let param_name = pool.intern_str("value");
    let callee_decl = ryo_core::declaration::DeclId::synthetic(20);
    let mut callee_builder = TirBuilder::new(
        callee_name,
        vec![ryo_core::tir::TirParam::new(
            BindingId::from_index(0),
            param_name,
            target,
            ParamMode::Move,
            span,
        )],
        target,
        span,
    )
    .with_layout_context(&pool)
    .with_decl(callee_decl);
    let callee_read = callee_builder.var(BindingId::from_index(0), target, span);
    let callee_return = callee_builder.unary(TirTag::Return, pool.void(), callee_read, span);
    let callee = callee_builder.finish(&[callee_return]);

    let caller_name = pool.intern_str("caller");
    let caller_decl = ryo_core::declaration::DeclId::synthetic(21);
    let mut caller_builder = TirBuilder::new(
        caller_name,
        vec![ryo_core::tir::TirParam::new(
            BindingId::from_index(0),
            param_name,
            source,
            ParamMode::Move,
            span,
        )],
        target,
        span,
    )
    .with_layout_context(&pool)
    .with_decl(caller_decl);
    let caller_read = caller_builder.var(BindingId::from_index(0), source, span);
    let call = caller_builder.call(
        callee_decl,
        callee_name,
        &[caller_read],
        &[ParamMode::Move],
        target,
        span,
    );
    let caller_return = caller_builder.unary(TirTag::Return, pool.void(), call, span);
    let caller = caller_builder.finish(&[caller_return]);
    let tirs = vec![callee, caller];
    let flows = tirs
        .iter()
        .map(|tir| ryo_core::flow::Flow::build(tir, &pool))
        .collect::<Vec<_>>();
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = ryo_frontend::ownership::check(&tirs, &flows, &pool, &mut sink);
    assert!(!sink.has_errors(), "{sink:?}");

    Codegen::new_jit()
        .expect("JIT")
        .compile_and_dump_ir(&tirs, &flows, &pool, &sidecar)
        .expect("alternating aggregate emission must not overflow the compiler stack");
    println!("{COMPLETED}");
}
