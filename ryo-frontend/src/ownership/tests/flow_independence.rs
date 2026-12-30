use super::super::*;
use super::common::*;
use ryo_core::compilation::CompilationContext;
use ryo_core::flow::{DropPosition, Flow};
use ryo_core::tir::TirData;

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
fn nested_loop_drop_order_matches_source_contract() {
    let src = concat!(
        "fn main():\n",
        "\touter = \"outer heap value 012345678901234567890123456789\" + \"!\"\n",
        "\tmut i = 0\n",
        "\twhile i < 1:\n",
        "\t\tmut j = 0\n",
        "\t\twhile j < 1:\n",
        "\t\t\tinner = \"inner heap value 012345678901234567890123456789\" + \"!\"\n",
        "\t\t\tif j == 0:\n",
        "\t\t\t\tbreak\n",
        "\t\t\tprint(inner)\n",
        "\t\tafter_inner = \"after inner heap value 012345678901234567890\" + \"!\"\n",
        "\t\tif i == 0:\n",
        "\t\t\tbreak\n",
        "\t\tprint(after_inner)\n",
        "\t\ti += 1\n",
        "\tprint(outer)\n",
    );
    let (diags, mut sidecar, tirs, _context) = check_src_full(src);
    assert!(diags.is_empty(), "{diags:?}");
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    let actual: Vec<_> = sidecar
        .drops
        .iter()
        .map(|drop| (drop.target.raw(), drop.position))
        .collect();
    let after = |inst| DropPosition::AfterStep {
        inst: ValueId::from_raw(inst),
    };
    // Exact pre-migration source-order contract captured from d5e6e52.
    assert_eq!(
        actual,
        vec![
            (3, after(43)),
            (17, after(24)),
            (30, after(37)),
            (1, after(3)),
            (2, after(3)),
            (15, after(17)),
            (16, after(17)),
            (28, after(30)),
            (29, after(30)),
            (17, after(22)),
            (30, after(35)),
        ]
    );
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
fn move_chain_through_two_locals_does_not_resurrect_source() {
    let src = "fn take(move value: str):\n\tprint(value)\nfn run(move value: str):\n\tfirst = value\n\tsecond = first\n\ttake(first)\n\tprint(second)\nfn main():\n\trun(\"heap payload that needs cleanup\" + \"!\")\n";
    let diags = check_src(src);
    let use_after_move: Vec<_> = diags
        .iter()
        .filter(|diag| diag.code == DiagCode::UseAfterMove)
        .collect();
    assert_eq!(
        use_after_move.len(),
        1,
        "taking first after moving it into second must report UseAfterMove: {diags:?}"
    );
    assert_eq!(
        use_after_move[0].span.start,
        src.find("take(first)").expect("final take call"),
        "the diagnostic must point at the final take(first): {diags:?}"
    );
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
    let call_sites: Vec<_> = src.match_indices("str(view)").collect();
    assert_eq!(call_sites.len(), 3, "match, if, and loop call sites");
    for (diag, (start, _)) in materialize.iter().zip(&call_sites[1..]) {
        assert_eq!(
            diag.span.start, *start,
            "warning must point at the if or loop str(view) call: {diags:?}"
        );
        assert_eq!(
            diag.span.end,
            *start + "str(view)".len(),
            "warning span must cover exactly the str(view) call: {diags:?}"
        );
    }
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
    later_parameter_read: bool,
) -> (
    Flow,
    ryo_core::types::InternPool,
    Tir,
    ryo_core::flow::PlaceId,
    TirRef,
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
    let (target, replacement, destination, mut roots) = if assignment {
        let decl = builder.var_decl(local, true, str_ty, first, Span::EMPTY);
        let assign = builder.assign(local, str_ty, second, Span::EMPTY);
        let replacement = builder.assign(local, str_ty, TirRef::param(0), Span::EMPTY);
        (assign, replacement, decl, vec![decl, assign])
    } else {
        let decl = builder.var_decl(local, false, str_ty, first, Span::EMPTY);
        let replacement = builder.var_decl(local, false, str_ty, TirRef::param(0), Span::EMPTY);
        (decl, replacement, decl, vec![decl])
    };
    let later_read = later_parameter_read.then(|| {
        let local_read = builder.var(local, str_ty, Span::EMPTY);
        let print = pool.intern_str("print");
        let call = builder.call(
            ryo_core::declaration::DeclId::NONE,
            print,
            &[local_read],
            &[ParamMode::Borrow],
            pool.void(),
            Span::EMPTY,
        );
        let replacement = builder.call(
            ryo_core::declaration::DeclId::NONE,
            print,
            &[TirRef::param(0)],
            &[ParamMode::Borrow],
            pool.void(),
            Span::EMPTY,
        );
        roots.push(call);
        (call, replacement)
    });
    let tir = builder.finish(&roots);
    let flow = Flow::build(&tir, &pool);
    let home = flow.resolve(local).expect("local home");
    let mut transform = flow.transform().replace_value(
        ValueId::from_tir(target),
        flow.values().inst(ValueId::from_tir(replacement)).data,
    );
    if let Some((call, replacement)) = later_read {
        transform = transform.replace_value(
            ValueId::from_tir(call),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        );
    }
    let transformed = transform
        .finish(&pool)
        .expect("move-str parameter replacement must be availability-valid");
    (transformed, pool, tir, home, destination)
}

fn assert_move_str_home_storage(assignment: bool) {
    use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};
    let (flow, pool, tir, home, target) = move_str_home_fixture(assignment, false);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    let plan = CleanupPlan::resolve(&flow, &sidecar, &pool)
        .expect("destination-local cleanup must resolve");
    let target = ValueId::from_tir(target);
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| sidecar.drops[release.drop].target == target)
        .map(|release| release.storage)
        .collect();
    assert!(
        !releases.is_empty(),
        "expected destination-local cleanup for {target:?}: {:?}",
        sidecar.drops
    );
    assert!(
        releases
            .iter()
            .all(|storage| *storage == ReleaseStorage::Binding(home)),
        "destination cleanup must use its local home: {releases:?}"
    );
}

fn assert_move_str_parameter_use_after_move(assignment: bool) {
    let (flow, pool, _tir, _home, _target) = move_str_home_fixture(assignment, true);
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    let diags = sink.into_diags();
    assert_eq!(
        diags
            .iter()
            .filter(|diag| diag.code == DiagCode::UseAfterMove)
            .count(),
        1,
        "the later parameter read must report the established diagnostic: {diags:?}"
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

#[test]
fn move_str_parameter_declaration_later_read_reports_use_after_move() {
    assert_move_str_parameter_use_after_move(false);
}

#[test]
fn move_str_parameter_assignment_later_read_reports_use_after_move() {
    assert_move_str_parameter_use_after_move(true);
}

fn conditional_parameter_move_fixture(
    two_destinations: bool,
) -> (
    Flow,
    ryo_core::types::InternPool,
    Tir,
    ryo_core::flow::PlaceId,
    Vec<(TirRef, ryo_core::flow::PlaceId)>,
) {
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};
    let mut pool = ryo_core::types::InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let params = vec![
        TirParam::new(
            ryo_core::tir::BindingId::from_index(0),
            pool.intern_str("p"),
            str_ty,
            ParamMode::Move,
            Span::EMPTY,
        ),
        TirParam::new(
            ryo_core::tir::BindingId::from_index(1),
            pool.intern_str("take"),
            bool_ty,
            ParamMode::Borrow,
            Span::EMPTY,
        ),
    ];
    let mut builder = TirBuilder::new(main, params, pool.void(), Span::EMPTY);
    let x = test_declare(&mut builder, pool.intern_str("x"), str_ty, true);
    let x_first = builder.str_const(pool.intern_str("x first"), str_ty, Span::EMPTY);
    let x_decl = builder.var_decl(x, true, str_ty, x_first, Span::EMPTY);
    let x_old = builder.str_const(pool.intern_str("x old"), str_ty, Span::EMPTY);
    let x_assign = builder.assign(x, str_ty, x_old, Span::EMPTY);
    let x_replacement = builder.assign(x, str_ty, TirRef::param(0), Span::EMPTY);
    let (y_decl, y_assign, y_replacement, mut roots) = if two_destinations {
        let y = test_declare(&mut builder, pool.intern_str("y"), str_ty, true);
        let y_first = builder.str_const(pool.intern_str("y first"), str_ty, Span::EMPTY);
        let decl = builder.var_decl(y, true, str_ty, y_first, Span::EMPTY);
        let y_old = builder.str_const(pool.intern_str("y old"), str_ty, Span::EMPTY);
        let assign = builder.assign(y, str_ty, y_old, Span::EMPTY);
        let replacement = builder.assign(y, str_ty, TirRef::param(0), Span::EMPTY);
        (
            Some((y, decl)),
            Some(assign),
            Some(replacement),
            vec![x_decl, decl],
        )
    } else {
        (None, None, None, vec![x_decl])
    };
    let condition = builder.var(
        ryo_core::tir::BindingId::from_index(1),
        bool_ty,
        Span::EMPTY,
    );
    let if_inst = builder.if_stmt(
        condition,
        &[x_assign],
        &[],
        y_assign.as_ref().map(std::slice::from_ref),
        pool.void(),
        Span::EMPTY,
    );
    roots.push(if_inst);
    let tir = builder.finish(&roots);
    let flow = Flow::build(&tir, &pool);
    let mut destinations = vec![(x_decl, flow.resolve(x).expect("x home"))];
    if let Some((y, decl)) = y_decl {
        destinations.push((decl, flow.resolve(y).expect("y home")));
    }
    let param_home = flow
        .places
        .iter()
        .position(|place| matches!(place, ryo_core::flow::Place::Param { index: 0, .. }))
        .map(|index| ryo_core::flow::PlaceId(index as u32))
        .expect("parameter home");
    let mut transform = flow.transform().replace_value(
        ValueId::from_tir(x_assign),
        flow.values().inst(ValueId::from_tir(x_replacement)).data,
    );
    if let Some((assign, replacement)) = y_assign.zip(y_replacement) {
        transform = transform.replace_value(
            ValueId::from_tir(assign),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        );
    }
    let transformed = transform
        .finish(&pool)
        .expect("conditional direct parameter moves must publish");
    (transformed, pool, tir, param_home, destinations)
}

#[test]
fn conditional_direct_parameter_move_preserves_not_taken_parameter_storage() {
    let (flow, pool, tir, param_home, destinations) = conditional_parameter_move_fixture(false);
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &sidecar, &pool)
        .expect("conditional parameter cleanup must resolve");
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| sidecar.drops[release.drop].target == ValueId::param(0))
        .map(|release| release.storage)
        .collect();
    assert!(
        !releases.is_empty(),
        "expected a not-taken parameter release"
    );
    assert!(
        releases
            .iter()
            .all(|storage| *storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(param_home)),
        "not-taken releases must use the original parameter home: {releases:?}"
    );
    let (decl, home) = destinations[0];
    let initial = tir.var_decl_view(decl).initializer;
    let if_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| tir.inst(value).tag == TirTag::IfStmt)
        .expect("conditional if");
    let else_block = flow
        .branch_arm_blocks(ValueId::from_tir(if_inst))
        .else_block;
    assert!(
        sidecar.drops.iter().any(|drop| {
            drop.target == initial
                && drop.binding == Some(home)
                && matches!(
                    drop.position,
                    ryo_core::flow::DropPosition::PreTerminator { block } if block == else_block
                )
        }),
        "the skipped arm must release the destination's initial value from its own home: {:?}",
        sidecar.drops
    );
}

#[test]
fn conditional_direct_parameter_move_uses_path_destination_storage() {
    for two_destinations in [false, true] {
        let (flow, pool, tir, _param_home, destinations) =
            conditional_parameter_move_fixture(two_destinations);
        let mut sink = DiagSink::new();
        let mut sidecar = check_flow(&flow, &pool, &mut sink);
        assert!(!sink.has_errors(), "{:?}", sink.into_diags());
        let sidecar = take_function_sidecar(&mut sidecar, tir.decl);
        let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &sidecar, &pool)
            .expect("conditional destination cleanup must resolve");
        for (decl, home) in destinations {
            let target = ValueId::from_tir(decl);
            let releases: Vec<_> = plan
                .releases
                .iter()
                .filter(|release| sidecar.drops[release.drop].target == target)
                .map(|release| release.storage)
                .collect();
            assert!(
                !releases.is_empty(),
                "expected destination cleanup for {target:?}: {:?}",
                sidecar.drops
            );
            assert!(
                releases.iter().all(|storage| {
                    *storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
                }),
                "destination {target:?} must use its own home: {releases:?}"
            );
        }
    }
}

#[test]
fn parameter_var_move_into_local_invalidates_later_parameter_read() {
    let diags = check_src(
        "fn consume(move p: str):\n\tx = p\n\tprint(p)\n\nfn main():\n\tconsume(\"heap payload that needs cleanup\")\n",
    );
    assert_eq!(
        diags
            .iter()
            .filter(|diag| diag.code == DiagCode::UseAfterMove)
            .count(),
        1,
        "moving a parameter through its Var read must invalidate the source: {diags:?}"
    );
}

#[test]
fn union_coercion_classification_uses_the_specific_call_argument() {
    let src = concat!(
        "errors G:\n",
        "\tB(str)\n",
        "fn read_union(value: G!int):\n",
        "\treturn\n",
        "fn take_union(move value: G!int):\n",
        "\treturn\n",
        "fn main():\n",
        "\tx: G.B!int = G.B(\"heap\")\n",
        "\tread_union(x)\n",
        "\ttake_union(x)\n",
    );
    let (mut tirs, _flows, context) = ownership_fixture(src);
    let pool = context.pool();
    let main = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "main")
        .expect("main body");
    let (read_call, take_call, coercion) = {
        let tir = &tirs[main];
        let find_call = |name| {
            (1..tir.instructions.len() as u32)
                .map(TirRef::from_raw)
                .find(|&value| {
                    tir.inst(value).tag == TirTag::Call
                        && pool.str(tir.call_view(value).name) == name
                })
                .unwrap_or_else(|| panic!("missing {name} call"))
        };
        let read_call = find_call("read_union");
        let take_call = find_call("take_union");
        let coercion = tir.call_view(read_call).args.at(0);
        (read_call, take_call, coercion)
    };
    let (callee, name) = {
        let call = tirs[main].call_view(take_call);
        (call.callee.expect("direct move call"), call.name)
    };
    let replacement = ryo_core::tir::call_extra::encode(
        &mut tirs[main].extra,
        callee,
        name,
        &[coercion],
        &[ryo_core::tir::ParamMode::Move],
    );
    let flow = Flow::try_build(&tirs[main], pool).expect("union fixture Flow");
    let updated = flow
        .transform()
        .replace_value(ValueId::from_tir(take_call), TirData::Extra(replacement))
        .finish(pool)
        .expect("shared coercion must remain available at both calls");
    let coercion = ValueId::from_tir(coercion);
    let TirData::UnOp(operand) = updated.values().inst(coercion).data else {
        panic!("union coercion must retain its source operand")
    };
    assert_eq!(updated.uses_of(coercion).len(), 2);

    let site_for = |call| {
        *updated
            .uses_of(coercion)
            .iter()
            .find(|site| site.user == ValueId::from_tir(call))
            .expect("call argument use")
    };
    let regions = crate::ownership::FlowRegions::new(&updated);
    let dead_stores = crate::ownership::DeadStoreAnalysis::default();
    let walk = crate::ownership::Walk::new(&regions, &updated, pool, &dead_stores, None);
    assert!(walk.borrow_only_union_coercion(coercion, operand, &site_for(read_call)));
    assert!(!walk.borrow_only_union_coercion(coercion, operand, &site_for(take_call)));
}

#[test]
fn same_call_duplicate_union_coercion_move_consumes_source() {
    let src = concat!(
        "errors G:\n",
        "\tB(str)\n",
        "fn check(borrowed: G!int, move moved: G!int):\n",
        "\treturn\n",
        "fn main():\n",
        "\tx: G.B!int = G.B(\"heap\")\n",
        "\ty: G!int = G.B(\"other\")\n",
        "\tcheck(x, y)\n",
    );
    let (mut tirs, _flows, context) = ownership_fixture(src);
    let pool = context.pool();
    let main = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "main")
        .expect("main body");
    let (call, coercion) = {
        let tir = &tirs[main];
        let call = (1..tir.instructions.len() as u32)
            .map(TirRef::from_raw)
            .find(|&value| {
                tir.inst(value).tag == TirTag::Call
                    && pool.str(tir.call_view(value).name) == "check"
            })
            .expect("direct check call");
        let coercion = tir.call_view(call).args.at(0);
        assert_eq!(tir.inst(coercion).tag, TirTag::ErrorUnionCoerce);
        (call, coercion)
    };
    let (callee, name) = {
        let view = tirs[main].call_view(call);
        (view.callee.expect("direct callee"), view.name)
    };
    let replacement = ryo_core::tir::call_extra::encode(
        &mut tirs[main].extra,
        callee,
        name,
        &[coercion, coercion],
        &[
            ryo_core::tir::ParamMode::Borrow,
            ryo_core::tir::ParamMode::Move,
        ],
    );
    let flow = Flow::try_build(&tirs[main], pool).expect("union call Flow");
    let flow = flow
        .transform()
        .replace_value(ValueId::from_tir(call), TirData::Extra(replacement))
        .finish(pool)
        .expect("same-typed duplicate uses must publish");
    let coercion = ValueId::from_tir(coercion);
    let uses = flow.uses_of(coercion);
    assert_eq!(uses.len(), 2);
    assert!(uses.iter().any(|site| {
        site.user == ValueId::from_tir(call)
            && site.kind == ryo_core::flow::UseKind::Operand { index: 0 }
    }));
    assert!(uses.iter().any(|site| {
        site.user == ValueId::from_tir(call)
            && site.kind == ryo_core::flow::UseKind::Operand { index: 1 }
    }));

    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, pool, &mut sink);
    let diags = sink.into_diags();
    let conflicts: Vec<_> = diags
        .iter()
        .filter(|diag| diag.code == DiagCode::MoveWhileBorrowedInCall)
        .collect();
    assert_eq!(
        conflicts.len(),
        1,
        "the shared coercion must report its borrow/move conflict: {diags:?}"
    );
    let sidecar = take_function_sidecar(&mut sidecar, tirs[main].decl);
    assert!(
        sidecar
            .transfers
            .iter()
            .any(|transfer| transfer.site == coercion),
        "the move occurrence must consume the source at the coercion: {diags:?}; {:?}",
        sidecar.transfers
    );
}

fn direct_copy_call_fixture(aliasing: bool) -> (Flow, ryo_core::types::InternPool) {
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};
    let mut pool = ryo_core::types::InternPool::new();
    let main = pool.intern_str("main");
    let int = pool.int();
    let param = TirParam::new(
        ryo_core::tir::BindingId::from_index(0),
        pool.intern_str("p"),
        int,
        if aliasing {
            ParamMode::Inout
        } else {
            ParamMode::Borrow
        },
        Span::EMPTY,
    );
    let mut builder = TirBuilder::new(main, vec![param], pool.void(), Span::EMPTY);
    let local = test_declare(&mut builder, pool.intern_str("x"), int, true);
    let one = builder.int_const(1, int, Span::EMPTY);
    let decl = builder.var_decl(local, true, int, one, Span::EMPTY);
    let parameter_var = ryo_core::tir::BindingId::from_index(0);
    let first = builder.var(
        if aliasing { parameter_var } else { local },
        int,
        Span::EMPTY,
    );
    let second = aliasing.then(|| builder.var(parameter_var, int, Span::EMPTY));
    let mut args = vec![first];
    args.extend(second);
    let modes: Vec<_> = args
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if aliasing && index == 0 {
                ParamMode::Inout
            } else {
                ParamMode::Borrow
            }
        })
        .collect();
    let callee = pool.intern_str("f");
    let call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &args,
        &modes,
        pool.void(),
        Span::EMPTY,
    );
    let direct_args = vec![TirRef::param(0); args.len()];
    let replacement = builder.call(
        ryo_core::declaration::DeclId::NONE,
        callee,
        &direct_args,
        &modes,
        pool.void(),
        Span::EMPTY,
    );
    let tir = builder.finish(&[decl, call]);
    let flow = Flow::build(&tir, &pool);
    let transformed = flow
        .transform()
        .replace_value(
            ValueId::from_tir(call),
            flow.values().inst(ValueId::from_tir(replacement)).data,
        )
        .finish(&pool)
        .expect("direct Copy parameter operands must publish");
    (transformed, pool)
}

#[test]
fn direct_copy_parameter_borrow_skips_instruction_traversal() {
    let (flow, pool) = direct_copy_call_fixture(false);
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
}

#[test]
fn direct_copy_parameter_inout_borrow_alias_reports_parameter_name() {
    let (flow, pool) = direct_copy_call_fixture(true);
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    let diags = sink.into_diags();
    let aliases: Vec<_> = diags
        .iter()
        .filter(|diag| diag.code == DiagCode::MutableAliasingViolation)
        .collect();
    assert_eq!(
        aliases.len(),
        1,
        "expected one Rule-7 diagnostic: {diags:?}"
    );
    assert_eq!(
        aliases[0].message,
        "cannot borrow `p` as immutable while it is mutably borrowed in the same call"
    );
}

#[test]
fn owned_local_return_retires_source_home_for_seat_analysis() {
    let src = "fn pass() -> str:\n\ts = \"returned heap payload that needs cleanup\" + \"!\"\n\treturn s\n\nfn main():\n\tprint(pass())\n";
    let (diags, sidecar, tirs, flows, _context) = check_src_full_with_flows(src);
    assert!(diags.is_empty(), "return must compile clean: {diags:?}");
    let tir = &tirs[0];
    let flow = &flows[0];
    let declaration = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::VarDecl)
        .expect("returned local declaration");
    let return_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Return)
        .expect("return instruction");
    let home = flow
        .local_of_decl(ValueId::from_tir(declaration))
        .expect("returned local home");
    let cleanup = sidecar.function(tir.decl).expect("return cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "the cleanup validator must agree that the return transfers ownership: {cleanup:?}"
        );
    }
    let analysis =
        ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("return seat analysis");
    let return_block = flow
        .term_block_of(ValueId::from_tir(return_inst))
        .expect("return block");
    let current = analysis
        .current_generations_at(
            ryo_core::flow::fire_points::FirePoint {
                block: return_block,
                ordinal: flow.block_steps(return_block).len() as u32,
            },
            home,
        )
        .expect("return state");
    assert!(
        current.is_empty(),
        "the return must retire the source home instead of leaving a live cleanup obligation: {current:?}"
    );
}

#[test]
fn saved_read_after_replacement_preserves_independent_generations() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let void = pool.void();
    let print = pool.intern_str("print");
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], void, span);
    let a = test_declare(&mut builder, pool.intern_str("a"), str_ty, true);
    let b = test_declare(&mut builder, pool.intern_str("b"), str_ty, false);
    let original_left = builder.str_const(pool.intern_str("original heap payload"), str_ty, span);
    let original_right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let original = builder.binary(
        TirTag::StrConcat,
        str_ty,
        original_left,
        original_right,
        span,
    );
    let a_declaration = builder.var_decl(a, true, str_ty, original, span);
    let read = builder.var(a, str_ty, span);
    let read_stmt = builder.unary(TirTag::ExprStmt, void, read, span);
    let replacement_left =
        builder.str_const(pool.intern_str("replacement heap payload"), str_ty, span);
    let replacement_right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let replacement = builder.binary(
        TirTag::StrConcat,
        str_ty,
        replacement_left,
        replacement_right,
        span,
    );
    let assign = builder.assign(a, str_ty, replacement, span);
    let a_read = builder.var(a, str_ty, span);
    let print_a = builder.call(
        ryo_core::declaration::DeclId::NONE,
        print,
        &[a_read],
        &all_borrow(&[a_read]),
        void,
        span,
    );
    let duplicate_read = builder.var(a, str_ty, span);
    let b_declaration = builder.var_decl(b, false, str_ty, duplicate_read, span);
    let replacement_b_declaration = builder.var_decl(b, false, str_ty, read, span);
    let b_read = builder.var(b, str_ty, span);
    let print_b = builder.call(
        ryo_core::declaration::DeclId::NONE,
        print,
        &[b_read],
        &all_borrow(&[b_read]),
        void,
        span,
    );
    let tir = builder.finish(&[
        a_declaration,
        read_stmt,
        assign,
        print_a,
        b_declaration,
        print_b,
    ]);
    let flow = Flow::build(&tir, &pool);
    let flow = flow
        .transform()
        .replace_value(
            ValueId::from_tir(b_declaration),
            flow.values()
                .inst(ValueId::from_tir(replacement_b_declaration))
                .data,
        )
        .finish(&pool)
        .expect("saved read after replacement must publish");
    flow.require_available(&pool)
        .expect("saved read after replacement must remain available");
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(
        !sink.has_errors(),
        "saved read and replacement must coexist: {:?}",
        sink.into_diags()
    );
    let cleanup = take_function_sidecar(&mut sidecar, tir.decl);
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "saved-read and replacement generations must have complete cleanup: {cleanup:?}"
        );
    }
    let a_home = flow.resolve(a).expect("a home");
    let b_home = flow.resolve(b).expect("b home");
    let analysis =
        ryo_core::flow::SeatAnalysis::analyze(&flow, &cleanup).expect("saved-read seat analysis");
    let b_block = flow
        .step_block_of(ValueId::from_tir(b_declaration))
        .expect("b declaration block");
    let b_ordinal = flow
        .block_steps(b_block)
        .iter()
        .position(|step| step.inst == ValueId::from_tir(b_declaration))
        .expect("b declaration step") as u32
        + 1;
    let point = ryo_core::flow::fire_points::FirePoint {
        block: b_block,
        ordinal: b_ordinal,
    };
    let a_generations = analysis
        .current_generations_at(point, a_home)
        .expect("a generations after transfer");
    let b_generations = analysis
        .current_generations_at(point, b_home)
        .expect("b generations after transfer");
    assert!(
        a_generations.contains(&ValueId::from_tir(replacement))
            && !a_generations.contains(&ValueId::from_tir(original)),
        "replacement B must remain in a after saved-read A transfers: {a_generations:?}"
    );
    assert!(
        b_generations.contains(&ValueId::from_tir(original))
            && !b_generations.contains(&ValueId::from_tir(replacement)),
        "saved-read A must remain in b without replacement B: {b_generations:?}"
    );
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &cleanup, &pool)
        .expect("saved-read cleanup plan");
    for (target, home) in [(b_declaration, b_home), (replacement, a_home)] {
        let target = ValueId::from_tir(target);
        let covered = plan.releases.iter().any(|release| {
            let drop = &cleanup.drops[release.drop];
            release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
                && analysis
                    .release_generations_at(release.point, home, drop)
                    .is_ok_and(|generations| generations.contains(&target))
        });
        assert!(
            covered,
            "{target:?} must retain its independent cleanup obligation: {:?}",
            plan.releases
        );
    }
}

fn assert_saved_read_preserves_joined_replacement(loop_backedge: bool, read_replacement: bool) {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let print = pool.intern_str("print");
    let span = ryo_core::span::Span::EMPTY;
    let params = vec![
        ryo_core::tir::TirParam::new(
            ryo_core::tir::BindingId::from_index(0),
            pool.intern_str("repeat"),
            bool_ty,
            ryo_core::tir::ParamMode::Borrow,
            span,
        ),
        ryo_core::tir::TirParam::new(
            ryo_core::tir::BindingId::from_index(1),
            pool.intern_str("replace"),
            bool_ty,
            ryo_core::tir::ParamMode::Borrow,
            span,
        ),
    ];
    let mut builder = ryo_core::tir::TirBuilder::new(main, params, void, span);
    let a = test_declare(&mut builder, pool.intern_str("a"), str_ty, true);
    let b = test_declare(&mut builder, pool.intern_str("b"), str_ty, false);
    let original_left = builder.str_const(pool.intern_str("original heap payload"), str_ty, span);
    let original_right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let original = builder.binary(
        TirTag::StrConcat,
        str_ty,
        original_left,
        original_right,
        span,
    );
    let a_declaration = builder.var_decl(a, true, str_ty, original, span);
    let saved_read = builder.var(a, str_ty, span);
    let saved_statement = builder.unary(TirTag::ExprStmt, void, saved_read, span);
    let replacement_left =
        builder.str_const(pool.intern_str("replacement heap payload"), str_ty, span);
    let replacement_right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let replacement = builder.binary(
        TirTag::StrConcat,
        str_ty,
        replacement_left,
        replacement_right,
        span,
    );
    let assignment = builder.assign(a, str_ty, replacement, span);
    let branch_condition = builder.var(ryo_core::tir::BindingId::from_index(1), bool_ty, span);
    let replacement_statements = if read_replacement {
        vec![assignment]
    } else {
        let replacement_read = builder.var(a, str_ty, span);
        let replacement_print = builder.call(
            ryo_core::declaration::DeclId::NONE,
            print,
            &[replacement_read],
            &all_borrow(&[replacement_read]),
            void,
            span,
        );
        vec![assignment, replacement_print]
    };
    let if_inst = builder.if_stmt(
        branch_condition,
        &replacement_statements,
        &[],
        None,
        void,
        span,
    );
    let branch = if loop_backedge {
        let loop_condition = builder.var(ryo_core::tir::BindingId::from_index(0), bool_ty, span);
        builder.while_loop(loop_condition, &[if_inst], void, span)
    } else {
        if_inst
    };
    let duplicate_read = builder.var(a, str_ty, span);
    let b_declaration = builder.var_decl(b, false, str_ty, duplicate_read, span);
    let replacement_b_declaration = builder.var_decl(b, false, str_ty, saved_read, span);
    let b_read = builder.var(b, str_ty, span);
    let print_b = builder.call(
        ryo_core::declaration::DeclId::NONE,
        print,
        &[b_read],
        &all_borrow(&[b_read]),
        void,
        span,
    );
    let tir = builder.finish(&[
        a_declaration,
        saved_statement,
        branch,
        b_declaration,
        print_b,
    ]);
    let flow = Flow::build(&tir, &pool);
    let flow = flow
        .transform()
        .replace_value(
            ValueId::from_tir(b_declaration),
            flow.values()
                .inst(ValueId::from_tir(replacement_b_declaration))
                .data,
        )
        .finish(&pool)
        .expect("saved read after a joined replacement must publish");
    flow.require_available(&pool)
        .expect("saved read after a joined replacement must remain available");
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(
        !sink.has_errors(),
        "saved read and joined replacement must coexist: {:?}",
        sink.into_diags()
    );
    let cleanup = take_function_sidecar(&mut sidecar, tir.decl);
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "joined generations must have independent complete cleanup: {cleanup:?}"
        );
    }
    let a_home = flow.resolve(a).expect("a home");
    let b_home = flow.resolve(b).expect("b home");
    let analysis = ryo_core::flow::SeatAnalysis::analyze(&flow, &cleanup)
        .expect("joined saved-read seat analysis");
    let b_block = flow
        .step_block_of(ValueId::from_tir(b_declaration))
        .expect("b declaration block");
    let b_ordinal = flow
        .block_steps(b_block)
        .iter()
        .position(|step| step.inst == ValueId::from_tir(b_declaration))
        .expect("b declaration step") as u32
        + 1;
    let point = ryo_core::flow::fire_points::FirePoint {
        block: b_block,
        ordinal: b_ordinal,
    };
    let a_generations = analysis
        .current_generations_at(point, a_home)
        .expect("a generations after transfer");
    let b_generations = analysis
        .current_generations_at(point, b_home)
        .expect("b generations after transfer");
    assert!(
        a_generations.contains(&ValueId::from_tir(replacement))
            && !a_generations.contains(&ValueId::from_tir(original)),
        "replacement B must remain in a after saved-read A transfers: {a_generations:?}"
    );
    assert!(
        b_generations.contains(&ValueId::from_tir(original))
            && !b_generations.contains(&ValueId::from_tir(replacement)),
        "saved-read A must remain in b without replacement B: {b_generations:?}"
    );
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &cleanup, &pool)
        .expect("joined saved-read cleanup plan");
    for (target, home) in [(b_declaration, b_home), (replacement, a_home)] {
        let target = ValueId::from_tir(target);
        let covered = plan.releases.iter().any(|release| {
            let drop = &cleanup.drops[release.drop];
            release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
                && analysis
                    .release_generations_at(release.point, home, drop)
                    .is_ok_and(|generations| generations.contains(&target))
        });
        assert!(
            covered,
            "{target:?} must keep an independent release after the joined transfer: {:?}",
            plan.releases
        );
    }
}

#[test]
fn joined_saved_read_preserves_replacement_generation() {
    assert_saved_read_preserves_joined_replacement(false, true);
}

#[test]
fn loop_backedge_saved_read_preserves_replacement_generation() {
    assert_saved_read_preserves_joined_replacement(true, true);
}

#[test]
fn joined_saved_read_with_replacement_read_preserves_replacement_generation() {
    assert_saved_read_preserves_joined_replacement(false, false);
}

#[test]
fn loop_backedge_saved_read_with_replacement_read_preserves_replacement_generation() {
    assert_saved_read_preserves_joined_replacement(true, false);
}

#[test]
fn continue_after_conditional_match_keeps_payload_release_in_its_arm() {
    let src = "enum Packet:\n\tText(str)\n\tEmpty\n\nfn main():\n\tmut i = 0\n\twhile i < 2:\n\t\ti += 1\n\t\tif i == 1:\n\t\t\tpacket = Packet.Text(int_to_str(i) + \" heap payload that needs cleanup\")\n\t\t\tmatch packet:\n\t\t\t\tText(payload):\n\t\t\t\t\tprint(\"text\")\n\t\t\t\tEmpty:\n\t\t\t\t\tprint(\"empty\")\n\t\tcontinue\n\tprint(\"done\")\n";
    let (diags, sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "conditional by-move match must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let tir = &tirs[0];
    let cleanup = sidecar.function(tir.decl).expect("loop cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "the path without the enum must not release its tokens: {cleanup:?}"
        );
    }
    let flow = &flows[0];
    let regions = FlowRegions::new(flow);
    let match_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Match)
        .expect("conditional match");
    let tokens = tir.match_by_move_owner_refs(match_inst, pool);
    assert_eq!(tokens.len(), 1, "one by-move payload token");
    for token in tokens {
        let releases: Vec<_> = cleanup
            .drops
            .iter()
            .filter(|drop| drop.target == token)
            .collect();
        assert_eq!(
            releases.len(),
            1,
            "the conditional token must have exactly one arm-local release: {:?}",
            cleanup.drops
        );
        let anchor = releases[0]
            .position
            .anchor_inst()
            .expect("arm-local payload release anchor");
        assert!(
            regions
                .match_arm_values(match_inst.into(), 0)
                .contains(&anchor),
            "the other if path must not release the conditional token: {releases:?}"
        );
    }
}

#[test]
fn shared_producer_uses_arm_local_destination_storage() {
    use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};

    let src = concat!(
        "fn choose(first: bool):\n",
        "\tsource = int_to_str(0) + \" shared heap payload that needs cleanup\"\n",
        "\tmatch first:\n",
        "\t\ttrue:\n",
        "\t\t\tx = source\n",
        "\t\t\tprint(x)\n",
        "\t\tfalse:\n",
        "\t\t\ty = source\n",
        "\t\t\tprint(y)\n",
    );
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "disjoint moves of one producer must be valid: {diags:?}"
    );
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = flows[0].clone();
    let cleanup = sidecar.function(tir.decl).expect("choose cleanup");
    let declaration = |name| {
        let name = pool.find_str(name).expect("declaration name");
        (1..tir.instructions.len() as u32)
            .map(TirRef::from_raw)
            .find_map(|value| {
                (tir.inst(value).tag == TirTag::VarDecl)
                    .then(|| (value, tir.var_decl_view(value)))
                    .filter(|(_, view)| tir.binding_name(view.id) == name)
            })
            .expect("local declaration")
    };
    let source = ValueId::from_tir(declaration("source").0);
    let x_home = flow.resolve(declaration("x").1.id).expect("x home");
    let y_home = flow.resolve(declaration("y").1.id).expect("y home");
    let plan = CleanupPlan::resolve(&flow, cleanup, pool).expect("shared-producer cleanup plan");
    let logical: Vec<_> = cleanup
        .drops
        .iter()
        .enumerate()
        .filter(|(_, drop)| drop.target == source)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(logical.len(), 1, "one logical shared-generation release");
    let shared: Vec<_> = plan.releases_for(logical[0]).collect();
    assert_eq!(shared.len(), 2, "one planned choice per match arm");
    let storages: Vec<_> = shared.iter().map(|release| release.storage).collect();
    assert!(
        storages.contains(&ReleaseStorage::Binding(x_home)),
        "the x arm must release through x's home: {shared:?}"
    );
    assert!(
        storages.contains(&ReleaseStorage::Binding(y_home)),
        "the y arm must release through y's home: {shared:?}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn nested_local_move_reseat_records_destination_owner() {
    let src = "fn choose(move p: str, outer: bool, inner: bool):\n\ta = p\n\tmut s = \"old heap payload that needs cleanup\" + \"!\"\n\tif outer:\n\t\tif inner:\n\t\t\ts = a\n\t\telse:\n\t\t\ts = \"other heap payload that needs cleanup\" + \"?\"\n\telse:\n\t\tprint(\"unchanged\")\n";
    let (diags, _sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "nested destination reseat must be valid: {diags:?}"
    );
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = &flows[0];
    let declaration = |name| {
        let name = pool.find_str(name).expect("binding name");
        (1..tir.instructions.len() as u32)
            .map(TirRef::from_raw)
            .find(|&r| {
                tir.inst(r).tag == TirTag::VarDecl
                    && tir.binding_name(tir.var_decl_view(r).id) == name
            })
            .expect("binding declaration")
    };
    let a_home = flow.local_of_decl(declaration("a")).expect("a home");
    let s_home = flow.local_of_decl(declaration("s")).expect("s home");
    let own = super::super::cleanup_validation::take_test_ownership(tir.name)
        .expect("captured nested reseat ownership");
    let reseat = own
        .reseat_drops
        .iter()
        .find(|reseat| reseat.home == s_home)
        .expect("destination reseat record");
    assert!(
        reseat.reseat_owners.contains(&Owner(s_home)),
        "reseat_owners must contain the destination owner selected by rebind_to_init: {reseat:?}"
    );
    assert!(
        !reseat.reseat_owners.contains(&Owner(a_home)),
        "the source home must not replace the destination owner: {reseat:?}"
    );
}

#[test]
fn nested_parameter_move_conflict_returns_error_instead_of_panicking() {
    let src = "fn nested(move p: str, outer: bool, inner: bool):\n\tmut x = \"x\"\n\tif outer:\n\t\tif inner:\n\t\t\tx = p\n\t\tprint(\"inner join\")\n\tprint(\"outer join\")\n";
    let (diags, mut sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "nested parameter move must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let tir = &tirs[0];
    let flow = flows[0].clone();
    let outer_if = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&value| tir.inst(value).tag == TirTag::IfStmt)
        .nth(1)
        .expect("outer conditional");
    let mut cleanup = take_function_sidecar(&mut sidecar, tir.decl);
    cleanup.drops.push(ryo_core::flow::DropOp {
        position: ryo_core::flow::DropPosition::AfterStep {
            inst: outer_if.into(),
        },
        target: ValueId::param(0),
        binding: None,
        span: tir.span(outer_if),
    });
    cleanup.seal();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &cleanup, pool)
    }));
    let resolution = result.expect("parameter conflict formatting must not panic");
    let error = resolution
        .err()
        .expect("the later join has mixed parameter storage options");
    assert!(
        error.contains("noncanonical cleanup choices"),
        "unexpected error: {error}"
    );
}

#[test]
fn aggregate_field_arm_retires_root_generation_at_join() {
    let src = "struct Person:\n\tname: str\n\nfn choose(move person: Person, choice: bool) -> str:\n\treturn match choice:\n\t\ttrue: person.name\n\t\tfalse: \"fallback\"\n\nfn main():\n\tprint(choose(Person{name=\"heap payload that needs cleanup\" + \"!\"}, true))\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "an aggregate field arm must move its root cleanly: {diags:?}"
    );
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = &flows[0];
    let cleanup = sidecar.function(tir.decl).expect("aggregate arm cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "the root and result must have independent cleanup: {cleanup:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("aggregate field arm cleanup plan");
    let match_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Match)
        .expect("aggregate result match");
    let join = flow
        .forward_order()
        .find_map(|block| match flow.term(block) {
            ryo_core::flow::Terminator::Switch {
                match_inst: inst,
                join: Some(join),
                ..
            } if *inst == ValueId::from_tir(match_inst) => Some(*join),
            _ => None,
        })
        .expect("match join");
    let param_home = flow
        .places
        .iter()
        .position(|place| matches!(place, ryo_core::flow::Place::Param { index: 0, .. }))
        .map(|index| ryo_core::flow::PlaceId(index as u32))
        .expect("root parameter home");
    let root_releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| {
            release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(param_home)
        })
        .collect();
    assert_eq!(
        root_releases.len(),
        1,
        "the non-consuming arm must retain one root release; the consuming arm transfers it: {root_releases:?}"
    );
    assert_ne!(
        root_releases[0].point.block, join,
        "the root release must belong to the non-consuming arm, not the joined result"
    );
}

#[test]
fn shared_scalar_dag_operand_visits_stay_linear() {
    fn visits(depth: usize) -> usize {
        let mut pool = InternPool::new();
        let main = pool.intern_str("main");
        let int = pool.int();
        let void = pool.void();
        let span = ryo_core::span::Span::EMPTY;
        let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], void, span);
        let zero = builder.int_const(0, int, span);
        let one = builder.int_const(1, int, span);
        let mut value = builder.binary(TirTag::IAdd, int, zero, one, span);
        let mut statements = vec![value];
        let mut replacements = Vec::new();
        for index in 1..depth {
            let left = builder.int_const(index as i64, int, span);
            let right = builder.int_const(index as i64, int, span);
            let node = builder.binary(TirTag::IAdd, int, left, right, span);
            if index + 1 < depth {
                statements.push(node);
            }
            replacements.push((node, value));
            value = node;
        }
        let call = builder.call(
            ryo_core::declaration::DeclId::NONE,
            pool.intern_str("borrow_scalar"),
            &[value],
            &[ryo_core::tir::ParamMode::Borrow],
            int,
            span,
        );
        let statement = builder.unary(TirTag::Return, int, call, span);
        statements.push(statement);
        let tir = builder.finish(&statements);
        let flow = Flow::build(&tir, &pool);
        let mut transform = flow.transform();
        for (node, previous) in replacements {
            transform = transform.replace_value(
                ValueId::from_tir(node),
                TirData::BinOp {
                    lhs: ValueId::from_tir(previous),
                    rhs: ValueId::from_tir(previous),
                },
            );
        }
        let flow = transform
            .finish(&pool)
            .expect("shared arithmetic DAG must publish");
        flow.require_available(&pool)
            .expect("shared arithmetic DAG must be available");
        super::super::BORROW_OPERAND_VISITS.set(0);
        let mut sink = DiagSink::new();
        let _sidecar = check_flow(&flow, &pool, &mut sink);
        assert!(!sink.has_errors(), "{:?}", sink.into_diags());
        super::super::BORROW_OPERAND_VISITS.get()
    }

    let small = visits(8);
    let large = visits(12);
    assert!(
        large <= small * 3,
        "shared operand visits must grow linearly: depth 8 {small}, depth 12 {large}"
    );
}

#[test]
fn ordinary_replacements_do_not_rescan_flow_steps_per_assignment() {
    fn scans(replacements: usize) -> usize {
        let mut source = String::from("fn main():\n\tmut value = \"start heap payload\" + \"!\"\n");
        for index in 0..replacements {
            source.push_str(&format!(
                "\tvalue = \"replacement {index} heap payload\" + \"!\"\n"
            ));
        }
        super::super::SAVED_READ_SCANNED_STEPS.set(0);
        let (diags, _sidecar, _tirs, _context) = check_src_full(&source);
        assert!(
            diags
                .iter()
                .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
            "ordinary replacements must be valid: {diags:?}"
        );
        super::super::SAVED_READ_SCANNED_STEPS.get()
    }

    let small = scans(8);
    let large = scans(16);
    assert!(
        large <= small * 3,
        "saved-read lookup must not scan every step per assignment: A=8 {small}, A=16 {large}"
    );
}

#[test]
fn mixed_exact_storage_alternatives_stay_exact() {
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let span = ryo_core::span::Span::EMPTY;
    let params = vec![
        TirParam::new(
            ryo_core::tir::BindingId::from_index(0),
            pool.intern_str("choice"),
            bool_ty,
            ParamMode::Borrow,
            span,
        ),
        TirParam::new(
            ryo_core::tir::BindingId::from_index(1),
            pool.intern_str("p"),
            str_ty,
            ParamMode::Move,
            span,
        ),
        TirParam::new(
            ryo_core::tir::BindingId::from_index(2),
            pool.intern_str("q"),
            str_ty,
            ParamMode::Move,
            span,
        ),
    ];
    let mut builder = TirBuilder::new(main, params, void, span);
    let x = test_declare(&mut builder, pool.intern_str("x"), str_ty, true);
    let original = builder.var(ryo_core::tir::BindingId::from_index(1), str_ty, span);
    let direct_declaration = builder.var_decl(x, true, str_ty, TirRef::param(1), span);
    let declaration = builder.var_decl(x, true, str_ty, original, span);
    let saved_read = builder.var(x, str_ty, span);
    let saved_statement = builder.unary(TirTag::ExprStmt, void, saved_read, span);
    let q_value = builder.var(ryo_core::tir::BindingId::from_index(2), str_ty, span);
    let q_assignment = builder.assign(x, str_ty, q_value, span);
    let direct_q_assignment = builder.assign(x, str_ty, TirRef::param(2), span);
    let condition = builder.var(ryo_core::tir::BindingId::from_index(0), bool_ty, span);
    let branch = builder.if_stmt(condition, &[q_assignment], &[], None, void, span);
    let current_read = builder.var(x, str_ty, span);
    let saved_call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[current_read],
        &all_borrow(&[current_read]),
        void,
        span,
    );
    let replacement_call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[saved_read],
        &all_borrow(&[saved_read]),
        void,
        span,
    );
    let final_read = builder.var(x, str_ty, span);
    let final_call = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[final_read],
        &all_borrow(&[final_read]),
        void,
        span,
    );
    let tir = builder.finish(&[declaration, saved_statement, branch, saved_call, final_call]);
    let flow = build_flow(&tir, &pool);
    let flow = flow
        .transform()
        .replace_value(
            ValueId::from_tir(declaration),
            flow.values()
                .inst(ValueId::from_tir(direct_declaration))
                .data,
        )
        .replace_value(
            ValueId::from_tir(q_assignment),
            flow.values()
                .inst(ValueId::from_tir(direct_q_assignment))
                .data,
        )
        .replace_value(
            ValueId::from_tir(saved_call),
            flow.values().inst(ValueId::from_tir(replacement_call)).data,
        )
        .finish(&pool)
        .expect("conditional saved borrow must publish");
    flow.require_available(&pool)
        .expect("conditional saved borrow must remain available");
    let outer_join_call = saved_call;
    let old_init = declaration;
    let mut cleanup = FunctionSidecar::for_analysis(&flow, &pool).expect("analysis cleanup");
    cleanup.assign_binding[q_assignment.index()] = Some(declaration.into());
    cleanup.drops.clear();
    cleanup.drops.push(ryo_core::flow::DropOp {
        position: ryo_core::flow::DropPosition::AfterStep {
            inst: outer_join_call.into(),
        },
        target: ValueId::from_tir(old_init),
        binding: None,
        span: tir.span(outer_join_call),
    });
    cleanup.seal();
    let order: Vec<u32> = (0..tir.instructions.len() as u32)
        .map(|index| {
            if index == 0 {
                0
            } else {
                flow.order_of(TirRef::from_raw(index)).unwrap_or(0)
            }
        })
        .collect();
    let (reassign_orders, _, decl_of_init, assign_value_of) =
        binding_value_maps(&FlowRegions::new(&flow), &cleanup, &order);
    exit_frees::canonicalize_current_home_releases(
        &FlowRegions::new(&flow),
        &flow,
        &Ownership::default(),
        &order,
        &mut cleanup,
        &decl_of_init,
        &assign_value_of,
        &reassign_orders,
    );
    cleanup.seal();
    let exact = cleanup
        .drops
        .iter()
        .find(|drop| drop.target == ValueId::from_tir(old_init))
        .expect("exact release");
    assert_eq!(
        exact.binding, None,
        "mixed Binding(home) and Value(old) alternatives must remain exact: {exact:?}"
    );

    let late_error = match ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &cleanup, &pool) {
        Ok(plan) => panic!(
            "a later point must not emit mixed storage alternatives together: {:?}",
            plan.releases
        ),
        Err(error) => error,
    };
    assert!(
        late_error.contains("noncanonical cleanup choices"),
        "unexpected resolver error: {late_error}"
    );

    let arms = flow.branch_arm_blocks(branch);
    let exact_index = cleanup
        .drops
        .iter()
        .position(|drop| drop.target == ValueId::from_tir(old_init))
        .expect("exact release index");
    cleanup.drops[exact_index].position =
        ryo_core::flow::DropPosition::BlockStart { block: arms.join };
    cleanup.seal();
    let analysis = ryo_core::flow::SeatAnalysis::analyze(&flow, &cleanup).expect("seat analysis");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &cleanup, &pool)
        .expect("predecessor entry points must retain their path-specific storage");
    let releases: Vec<_> = plan.releases_for(exact_index).collect();
    assert_eq!(
        releases.len(),
        2,
        "one release per incoming edge: {releases:?}"
    );
    let x_home = flow.local_of_decl(declaration).expect("x home");
    assert!(
        releases.iter().any(|release| {
            release.position
                == ryo_core::flow::DropPosition::AfterEdge {
                    from: arms.then_block,
                    to: arms.join,
                }
                && release.storage
                    == ryo_core::flow::cleanup::ReleaseStorage::Value(ValueId::from_tir(old_init))
        }),
        "the replacement edge must release exact old storage without touching q: {releases:?}"
    );
    assert!(
        releases.iter().any(|release| {
            release.position
                == ryo_core::flow::DropPosition::AfterEdge {
                    from: arms.else_block,
                    to: arms.join,
                }
                && release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(x_home)
        }),
        "the unchanged edge must release the old home contents: {releases:?}"
    );
    let final_block = flow.step_block_of(final_call).expect("final call block");
    let final_ordinal = flow
        .block_steps(final_block)
        .iter()
        .position(|step| step.inst == ValueId::from_tir(final_call))
        .expect("final call step") as u32;
    let final_generations = analysis
        .current_generations_at(
            ryo_core::flow::fire_points::FirePoint {
                block: final_block,
                ordinal: final_ordinal,
            },
            x_home,
        )
        .expect("generations before the final read");
    assert!(
        final_generations.contains(&ValueId::from_tir(q_assignment)),
        "q must remain alive through its final read: {final_generations:?}; {releases:?}"
    );
}
