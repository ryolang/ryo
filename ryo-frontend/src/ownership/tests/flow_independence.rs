use super::super::*;
use super::common::*;
use ryo_core::compilation::CompilationContext;
use ryo_core::flow::Flow;

fn ownership_fixture(src: &str) -> (Vec<Tir>, Vec<Flow>, CompilationContext) {
    let (_diags, _sidecar, tirs, context) = check_src_full(src);
    let flows = tirs
        .iter()
        .map(|tir| Flow::try_build(tir, context.pool()).expect("verified Flow fixture"))
        .collect();
    (tirs, flows, context)
}

fn assert_matches_without_tir(src: &str) {
    let (tirs, flows, context) = ownership_fixture(src);
    let pool = context.pool();
    let mut expected_sink = DiagSink::new();
    let expected = check(&tirs, &flows, pool, &mut expected_sink);
    drop(tirs);

    let mut actual_sink = DiagSink::new();
    let actual = check_flows(&flows, pool, &mut actual_sink);
    assert_eq!(actual, expected);
    assert_eq!(actual_sink.into_diags(), expected_sink.into_diags());
}

#[test]
fn ownership_matches_tir_transition_fixture_without_tir_input() {
    let src = "fn main():\n\tmut i = 0\n\twhile i < 2:\n\t\ti += 1\n";
    let (tirs, flows, context) = ownership_fixture(src);
    let tir = tirs.into_iter().next().expect("main body");
    let flow = flows.into_iter().next().expect("main Flow");
    let pool = context.pool();
    let mut expected_sink = DiagSink::new();
    let expected = check(
        std::slice::from_ref(&tir),
        std::slice::from_ref(&flow),
        pool,
        &mut expected_sink,
    );
    drop(tir);

    let mut actual_sink = DiagSink::new();
    let actual = check_flow(&flow, pool, &mut actual_sink);
    assert_eq!(actual, expected);
    assert_eq!(actual_sink.into_diags(), expected_sink.into_diags());
}

#[test]
fn nested_loops_and_jumps_match_without_tir() {
    assert_matches_without_tir(concat!(
        "fn main():\n",
        "\ts = \"0123456789012345678901234567890123456789\" + \"!\"\n",
        "\tv = s[0:3]\n",
        "\tmut i = 0\n",
        "\twhile i < 2 and true:\n",
        "\t\tmut j = 0\n",
        "\t\twhile j < 2 or false:\n",
        "\t\t\tprint(v)\n",
        "\t\t\tif j == 0:\n",
        "\t\t\t\tj += 1\n",
        "\t\t\t\tcontinue\n",
        "\t\t\telse:\n",
        "\t\t\t\tbreak\n",
        "\t\t\tj += 1\n",
        "\t\ti += 1\n",
        "\tprint(v)\n",
    ));
}

#[test]
fn short_circuit_values_match_without_tir() {
    assert_matches_without_tir(concat!(
        "fn choose(a: bool, b: bool, move s: str) -> str:\n",
        "\tif a and b:\n",
        "\t\treturn s\n",
        "\treturn \"fallback\" + \"!\"\n\n",
        "fn main():\n",
        "\tprint(choose(true, false, \"value\"))\n",
    ));
}

#[test]
fn match_joins_and_by_move_payloads_match_without_tir() {
    assert_matches_without_tir(concat!(
        "enum Opt:\n",
        "\tSome(str)\n",
        "\tNone\n\n",
        "fn render(move opt: Opt) -> str:\n",
        "\tresult = match opt:\n",
        "\t\tSome(value): value\n",
        "\t\tNone: \"none\" + \"!\"\n",
        "\treturn result\n\n",
        "fn main():\n",
        "\tprint(render(Opt.Some(\"alice\")))\n",
    ));
}

#[test]
fn early_returns_match_without_tir() {
    assert_matches_without_tir(concat!(
        "fn first(flag: bool, move s: str) -> str:\n",
        "\tother = \"other\" + \"!\"\n",
        "\tif flag:\n",
        "\t\treturn s\n",
        "\tprint(other)\n",
        "\treturn s\n\n",
        "fn main():\n",
        "\tprint(first(true, \"value\"))\n",
    ));
}

#[test]
fn try_propagation_matches_without_tir() {
    assert_matches_without_tir(concat!(
        "error Missing\n",
        "error Invalid\n\n",
        "fn find(id: int) -> (Missing | Invalid)!str:\n",
        "\tif id == 0:\n",
        "\t\treturn Missing\n",
        "\tif id < 0:\n",
        "\t\treturn Invalid\n",
        "\treturn \"user\" + \"!\"\n\n",
        "fn load(id: int) -> !str:\n",
        "\tname = try find(id)\n",
        "\treturn name\n\n",
        "fn main():\n",
        "\tname = load(1) catch as err:\n",
        "\t\t_: err.message()\n",
        "\tprint(name)\n",
    ));
}

#[test]
fn views_match_without_tir() {
    assert_matches_without_tir(concat!(
        "fn scan(move s: str):\n",
        "\tv = s[0:2]\n",
        "\tw = v[1:2]\n",
        "\tprint(w)\n",
        "\tprint(s)\n\n",
        "fn main():\n",
        "\tscan(\"0123456789012345678901234567890123456789\" + \"!\")\n",
    ));
}

#[test]
fn inout_replacement_matches_without_tir() {
    assert_matches_without_tir(concat!(
        "fn replace(inout s: str):\n",
        "\ts = \"new\" + \"!\"\n\n",
        "fn main():\n",
        "\tmut s = \"old\" + \"!\"\n",
        "\treplace(&s)\n",
        "\tprint(s)\n",
    ));
}

#[test]
fn cfg_regions_match_tir_containment() {
    let src = concat!(
        "fn run(flag: bool, move s: str) -> str:\n",
        "\tmut i = 0\n",
        "\twhile i < 2 and flag:\n",
        "\t\tif flag:\n",
        "\t\t\tv = s[0:1]\n",
        "\t\t\tprint(v)\n",
        "\t\telse:\n",
        "\t\t\treturn s\n",
        "\t\ti += 1\n",
        "\treturn s\n",
    );
    let (tirs, flows, _context) = ownership_fixture(src);
    let tir = &tirs[0];
    let flow = &flows[0];
    let regions = crate::ownership::FlowRegions::new(flow);
    for root in 1..tir.instructions.len() {
        for target in 1..tir.instructions.len() {
            let root_tir = TirRef::from_raw(root as u32);
            let target_tir = TirRef::from_raw(target as u32);
            assert_eq!(
                regions.contains(ValueId::from_tir(root_tir), ValueId::from_tir(target_tir)),
                tir.contains_reachable(root_tir, target_tir),
                "containment mismatch for {root_tir:?} -> {target_tir:?}"
            );
        }
    }
    assert_eq!(
        regions.last_body_value(),
        tir.body_stmts().iter().next_back().map(ValueId::from_tir)
    );
}

#[test]
fn early_return_does_not_duplicate_enclosing_match_owner_cleanup() {
    let src = concat!(
        "enum Opt:\n",
        "\tSome(str)\n",
        "\tNone\n",
        "fn returning(flag: bool) -> str:\n",
        "\tpad = \"0123456789012345678901234567890123456789\"\n",
        "\to = Opt.Some(pad + \"!\")\n",
        "\tresult = match flag:\n",
        "\t\ttrue: match o:\n",
        "\t\t\tSome(v): v\n",
        "\t\t\tNone: \"none\"\n",
        "\t\tfalse: return \"early\"\n",
        "\treturn result\n",
        "fn main():\n",
        "\tprint(returning(true))\n",
    );
    let (diags, mut sidecar, tirs, _context) = check_src_full(src);
    assert!(diags.is_empty(), "{diags:?}");
    let owner: ValueId = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| tirs[0].inst(value).tag == TirTag::EnumLit)
        .expect("enum owner")
        .into();
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    let releases: Vec<_> = sidecar
        .drops
        .iter()
        .filter(|drop| drop.target == owner)
        .collect();
    let early_return = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| tirs[0].inst(value).tag == TirTag::Return)
        .expect("outer early return");
    assert_eq!(
        releases.len(),
        2,
        "the inner None path and outer early return each need exactly one release: {releases:?}"
    );
    assert_eq!(
        releases
            .iter()
            .filter(|drop| { drop.position.anchor_inst() == Some(ValueId::from_tir(early_return)) })
            .count(),
        1,
        "the outer early return must keep its arm-local release: {releases:?}"
    );
}

#[test]
fn unavailable_flow_is_rejected_without_mutating_a_verified_body() {
    let (valid_tirs, valid_flows, valid_context) =
        ownership_fixture("fn main():\n\tmut i = 0\n\twhile i < 2:\n\t\ti += 1\n");
    let valid_pool = valid_context.pool();
    let expected = check_flows(&valid_flows, valid_pool, &mut DiagSink::new());
    drop(valid_tirs);

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], int, Span::EMPTY);
    let scrutinee = builder.bool_const(true, pool.bool_(), Span::EMPTY);
    let one = builder.int_const(1, int, Span::EMPTY);
    let two = builder.bool_const(false, pool.bool_(), Span::EMPTY);
    let match_ = builder.match_expr(
        scrutinee,
        int,
        &[
            ryo_core::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(one),
            },
            ryo_core::tir::TypedMatchArm {
                span: Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(two),
            },
        ],
        Span::EMPTY,
    );
    let ret = builder.unary(TirTag::Return, int, match_, Span::EMPTY);
    let tir = builder.finish(&[ret]);
    let malformed = Flow::build(&tir, &pool);
    malformed
        .require_analysis(&pool)
        .expect("the malformed body is consistently stamped");
    assert!(malformed.require_available(&pool).is_err());

    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_flow(&malformed, &pool, &mut DiagSink::new())
    }));
    assert!(
        rejected.is_err(),
        "the Flow-only ownership boundary must reject unavailable operations"
    );

    valid_flows[0].require_available(valid_pool).unwrap();
    let actual = check_flows(&valid_flows, valid_pool, &mut DiagSink::new());
    assert_eq!(actual, expected);
}

#[test]
fn e0138_diagnostic_preserves_value_wording() {
    let src = "fn show(s: str) -> str:\n\tresult = match true:\n\t\ttrue: s\n\t\tfalse: \"other\"\n\treturn result\n";
    let diags = check_src(src);
    let diag = diags
        .iter()
        .find(|diag| diag.code == DiagCode::MatchValueArmBorrowed)
        .expect("E0138 diagnostic");
    assert_eq!(
        diag.message,
        "match value arms cannot yield values borrowed from the caller"
    );
}

#[test]
fn match_arm_copies_do_not_create_warning_sites() {
    let src = concat!(
        "fn main():\n",
        "\traw = \"0123456789012345678901234567890123456789\" + \"!\"\n",
        "\tview = raw[0:2]\n",
        "\tmatch true:\n",
        "\t\ttrue:\n",
        "\t\t\tcopy = str(view)\n",
        "\t\t\tbyte_copy = raw.to_bytes()\n",
        "\t\t\tprint(copy)\n",
        "\t\t\tprint(byte_copy)\n",
        "\t\tfalse:\n",
        "\t\t\tprint(\"no\")\n",
        "\tif true:\n",
        "\t\tcopy = str(view)\n",
        "\t\tprint(copy)\n",
        "\tmut i = 0\n",
        "\twhile i < 1:\n",
        "\t\tcopy = str(view)\n",
        "\t\tprint(copy)\n",
        "\t\ti += 1\n",
    );
    let diags = check_src(src);
    let materialize: Vec<_> = diags
        .iter()
        .filter(|diag| diag.code == DiagCode::RedundantMaterialize)
        .collect();
    assert_eq!(
        materialize.len(),
        2,
        "only the if and loop copies should warn: {diags:?}"
    );
    assert!(materialize[0].span.start < materialize[1].span.start);
    assert_eq!(w0004_count(&diags), 0, "match-arm bytes copy: {diags:?}");
}

#[test]
fn diagnostics_match_without_tir() {
    assert_matches_without_tir(concat!(
        "fn earlier():\n",
        "\tdead = \"unused\" + \"!\"\n\n",
        "fn main():\n",
        "\ts = \"abc\" + \"!\"\n",
        "\tt = s\n",
        "\tprint(s)\n",
        "\tprint(t)\n",
    ));
}

fn move_str_home_fixture(
    assignment: bool,
) -> (
    Flow,
    ryo_core::types::InternPool,
    Tir,
    ryo_core::flow::PlaceId,
) {
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};
    let mut pool = ryo_core::types::InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let param = TirParam::new(
        ryo_core::tir::BindingId::from_index(0),
        pool.intern_str("p"),
        str_ty,
        ParamMode::Move,
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), str_ty, assignment);
    let first = builder.str_const(pool.intern_str("first heap value"), str_ty, Span::EMPTY);
    let second = builder.str_const(pool.intern_str("second heap value"), str_ty, Span::EMPTY);
    let (target, replacement, roots) = if assignment {
        let decl = builder.var_decl(local, true, str_ty, first, Span::EMPTY);
        let assign = builder.assign(local, str_ty, second, Span::EMPTY);
        let replacement = builder.assign(local, str_ty, TirRef::param(0), Span::EMPTY);
        (assign, replacement, vec![decl, assign])
    } else {
        let decl = builder.var_decl(local, false, str_ty, first, Span::EMPTY);
        let replacement = builder.var_decl(local, false, str_ty, TirRef::param(0), Span::EMPTY);
        (decl, replacement, vec![decl])
    };
    let tir = builder.finish(&roots);
    let flow = Flow::build(&tir, &pool);
    let home = flow.resolve(local).expect("local home");
    let transformed = flow
        .transform()
        .replace_value(
            ValueId::from_tir(target),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(&pool)
        .expect("move-str parameter replacement must be availability-valid");
    (transformed, pool, tir, home)
}

fn assert_move_str_home_storage(assignment: bool) {
    use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};
    let (flow, pool, tir, home) = move_str_home_fixture(assignment);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    let plan = CleanupPlan::resolve(&flow, &sidecar, &pool)
        .expect("parameter-targeted local cleanup must resolve");
    let releases: Vec<_> = sidecar
        .drops
        .iter()
        .zip(&plan.releases)
        .filter(|(drop, _)| drop.target == ValueId::param(0))
        .map(|(_, storage)| *storage)
        .collect();
    assert!(!releases.is_empty(), "expected parameter-targeted cleanup");
    assert!(
        releases
            .iter()
            .all(|storage| *storage == ReleaseStorage::Binding(home)),
        "parameter cleanup must use the new local home: {releases:?}"
    );
}

#[test]
fn move_str_parameter_declaration_resolves_to_local_home() {
    assert_move_str_home_storage(false);
}

#[test]
fn move_str_parameter_assignment_resolves_to_local_home() {
    assert_move_str_home_storage(true);
}
