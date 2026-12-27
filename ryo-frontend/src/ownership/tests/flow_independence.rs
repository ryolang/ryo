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
    assert_eq!(
        releases.len(),
        1,
        "the enclosing match owner must have only its existing arm-local release: {releases:?}"
    );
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
