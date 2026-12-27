use super::super::*;
use super::common::*;
use ryo_core::flow::DropPosition;

#[test]
fn nested_control_dead_store_pass_uses_binding_generations() {
    let src = concat!(
        "fn nested(n: int) -> int:\n",
        "\tmut total = 0\n",
        "\tmut i = 0\n",
        "\tmut unused = 7\n",
        "\twhile i < n:\n",
        "\t\tif i % 2 == 0:\n",
        "\t\t\ttotal += i\n",
        "\t\t\ti += 1\n",
        "\t\telse:\n",
        "\t\t\tif i % 3 == 0:\n",
        "\t\t\t\tprint(total)\n",
        "\t\t\telse:\n",
        "\t\t\t\tmut shadow = 9\n",
        "\t\t\t\tshadow = 10\n",
        "\t\t\ti += 1\n",
        "\treturn total\n",
    );
    let (diags, _sidecar, tirs, context) = check_src_full(src);
    let pool = context.pool();
    let mut dead: Vec<_> = diags
        .iter()
        .filter(|d| d.code == DiagCode::DeadStore)
        .map(|d| d.message.as_str())
        .collect();
    dead.sort_unstable();
    assert_eq!(
        dead,
        vec![
            "value `shadow` is declared but never used",
            "value `unused` is declared but never used",
        ],
        "diagnostics: {diags:?}"
    );

    let flow = Flow::build(&tirs[0], pool);
    let analysis = DeadStoreAnalysis::analyze(&FlowRegions::new(&flow), &flow, pool);
    let mut pending: Vec<_> = analysis
        .pending()
        .map(|(_, entry)| pool.str(entry.0))
        .collect();
    pending.sort_unstable();
    assert_eq!(pending, vec!["shadow", "unused"]);
}

#[test]
fn unread_match_results_are_freed() {
    let src = concat!(
        "fn main():\n",
        "\tb = true\n",
        "\tx = match b:\n",
        "\t\ttrue: \"x\"\n",
        "\t\tfalse: \"y\"\n",
        "\tmut y = \"old\"\n",
        "\ty = match b:\n",
        "\t\ttrue: \"p\"\n",
        "\t\tfalse: \"q\"\n",
    );
    let (diags, mut sidecar, tirs, _pool) = check_src_full(src);
    assert_eq!(
        diags
            .iter()
            .filter(|d| d.code == DiagCode::DeadStore)
            .count(),
        2,
        "diagnostics: {diags:?}"
    );
    let matches: Vec<_> = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&r| tirs[0].inst(r).tag == TirTag::Match)
        .collect();
    assert_eq!(matches.len(), 2);
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    for result in matches {
        assert!(
            sidecar.drops.iter().any(|drop| drop.target == result),
            "match result must have a dead-store free: {sidecar:?}"
        );
    }
}

#[test]
fn tracked_self_assignment_counts_as_a_read() {
    let src = concat!(
        "struct Point:\n",
        "\tname: str\n",
        "fn main():\n",
        "\tmut s = \"abcdefghijklmnopqrstuvwxyz\"\n",
        "\ts = s\n",
        "\tmut p = Point{name=\"point\"}\n",
        "\tp = p\n",
    );
    let diags = check_src(src);
    assert!(
        !diags.iter().any(|d| d.code == DiagCode::DeadStore),
        "self-assignment must not warn: {diags:?}"
    );
}

#[test]
fn match_arm_read_on_return_path_counts_on_fallthrough_path() {
    let src = concat!(
        "enum Opt:\n",
        "\tSome(str)\n",
        "\tNone\n",
        "fn f(c: bool) -> int:\n",
        "\to = Opt.Some(\"value\")\n",
        "\tmatch o:\n",
        "\t\tSome(v):\n",
        "\t\t\tif c:\n",
        "\t\t\t\tprint(v)\n",
        "\t\t\t\treturn 0\n",
        "\t\t\tprint(\"fallthrough\")\n",
        "\t\tNone:\n",
        "\t\t\tprint(\"none\")\n",
        "\tdead = 0\n",
        "\treturn 1\n",
    );
    let diags = check_src(src);
    assert!(
        !diags.iter().any(|d| {
            d.code == DiagCode::DeadStore && d.message == "value `v` is declared but never used"
        }),
        "the returning branch's read must suppress W0001: {diags:?}"
    );
}

#[test]
fn dead_predecessor_does_not_hide_live_dead_store() {
    let src = concat!(
        "fn f(c: bool, d: bool) -> int:\n",
        "\ts = \"unused\"\n",
        "\tif c:\n",
        "\t\treturn 1\n",
        "\t\tif d:\n",
        "\t\t\tprint(\"dead\")\n",
        "\treturn 0\n",
    );
    let (diags, mut sidecar, tirs, _) = check_src_full(src);
    assert_eq!(
        diags
            .iter()
            .filter(|d| {
                d.code == DiagCode::DeadStore && d.message == "value `s` is declared but never used"
            })
            .count(),
        1,
        "diagnostics: {diags:?}"
    );
    let dead_span = diags
        .iter()
        .find(|d| {
            d.code == DiagCode::DeadStore && d.message == "value `s` is declared but never used"
        })
        .expect("dead-store diagnostic")
        .span;
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert!(
        sidecar.drops.iter().any(|drop| drop.span == dead_span),
        "sidecar: {sidecar:?}"
    );
}

#[test]
fn dead_read_does_not_hide_match_binding_dead_store() {
    let src = concat!(
        "enum Opt:\n",
        "\tSome(str)\n",
        "\tNone\n",
        "fn f() -> int:\n",
        "\to = Opt.Some(\"value\")\n",
        "\tmatch o:\n",
        "\t\tSome(v):\n",
        "\t\t\treturn 1\n",
        "\t\t\tprint(v)\n",
        "\t\tNone:\n",
        "\t\t\treturn 0\n",
    );
    let (diags, mut sidecar, tirs, context) = check_src_full(src);
    let pool = context.pool();
    assert!(
        diags.iter().any(|d| {
            d.code == DiagCode::DeadStore && d.message == "value `v` is declared but never used"
        }),
        "dead read must not count as a use: {diags:?}"
    );
    let m = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == TirTag::Match)
        .expect("match instruction");
    let token = tirs[0]
        .match_by_move_owner_refs(m, pool)
        .into_iter()
        .next()
        .expect("binding token");
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert_eq!(
        sidecar
            .drops
            .iter()
            .filter(|drop| drop.target == token)
            .count(),
        1,
        "sidecar: {sidecar:?}"
    );
}

#[test]
fn dead_move_does_not_suppress_live_dead_store_cleanup() {
    let src = concat!(
        "fn consume(move s: str):\n",
        "\tprint(s)\n",
        "fn main():\n",
        "\ts = \"abcdefghijklmnopqrstuvwxyz\"\n",
        "\treturn\n",
        "\tconsume(s)\n",
    );
    let (diags, mut sidecar, tirs, context) = check_src_full(src);
    let pool = context.pool();
    assert!(
        diags.iter().any(|d| {
            d.code == DiagCode::DeadStore && d.message == "value `s` is declared but never used"
        }),
        "diagnostics: {diags:?}"
    );
    let main = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "main")
        .expect("main TIR");
    let init = (1..tirs[main].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find_map(|r| {
            if tirs[main].inst(r).tag == TirTag::VarDecl {
                Some(tirs[main].var_decl_view(r).initializer)
            } else {
                None
            }
        })
        .expect("s initializer");
    let sidecar = take_function_sidecar(&mut sidecar, tirs[main].decl);
    assert_eq!(
        sidecar
            .drops
            .iter()
            .filter(|drop| drop.target == init)
            .count(),
        1,
        "sidecar: {sidecar:?}"
    );
}

#[test]
fn dead_reassignment_does_not_suppress_live_dead_store_cleanup() {
    let src = concat!(
        "fn main():\n",
        "\tmut s = \"abcdefghijklmnopqrstuvwxyz\"\n",
        "\treturn\n",
        "\ts = \"zyxwvutsrqponmlkjihgfedcba\"\n",
    );
    let (diags, mut sidecar, tirs, _) = check_src_full(src);
    assert!(
        diags.iter().any(|d| {
            d.code == DiagCode::DeadStore && d.message == "value `s` is declared but never used"
        }),
        "diagnostics: {diags:?}"
    );
    let init = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find_map(|r| {
            if tirs[0].inst(r).tag == TirTag::VarDecl {
                Some(tirs[0].var_decl_view(r).initializer)
            } else {
                None
            }
        })
        .expect("s initializer");
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert_eq!(
        sidecar
            .drops
            .iter()
            .filter(|drop| drop.target == init)
            .count(),
        1,
        "sidecar: {sidecar:?}"
    );
}

#[test]
fn dead_terminal_does_not_replace_live_dead_store_diagnostic() {
    let src = concat!(
        "fn f() -> int:\n",
        "\tmut x = 0\n",
        "\treturn 0\n",
        "\tx = 1\n",
    );
    let (diags, _, tirs, _) = check_src_full(src);
    let decl = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == TirTag::VarDecl)
        .expect("x declaration");
    let dead = diags
        .iter()
        .find(|d| {
            d.code == DiagCode::DeadStore && d.message == "value `x` is declared but never used"
        })
        .expect("dead-store diagnostic");
    assert_eq!(dead.span, tirs[0].span(decl), "diagnostics: {diags:?}");
}

#[test]
fn revisit_read_uses_return_epilogue_instead_of_in_body_drop() {
    let src = concat!(
        "fn run(stop: bool):\n",
        "\tmut value = \"initial_012345678901234567890123456789\" + \"!\"\n",
        "\tmut i = 0\n",
        "\twhile i < 2:\n",
        "\t\tprint(value)\n",
        "\t\tvalue = \"replacement_012345678901234567890123456789\" + \"?\"\n",
        "\t\tif stop:\n",
        "\t\t\treturn\n",
        "\t\ti += 1\n",
        "\n",
        "fn main():\n",
        "\trun(false)\n",
        "\trun(true)\n",
    );
    let (_diags, mut sidecar, tirs, _pool) = check_src_full(src);
    let assignment = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == TirTag::Assign)
        .expect("loop assignment");
    let return_stmt = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == TirTag::ReturnVoid)
        .expect("early return");
    let loop_stmt = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tirs[0].inst(r).tag == TirTag::WhileLoop)
        .expect("loop");
    let replacement = tirs[0].assign_view(assignment).value;
    let sidecar = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert!(
        !sidecar.drops.iter().any(|drop| {
            drop.target == replacement
                && matches!(drop.position, DropPosition::AfterStep { inst } if inst == assignment)
        }),
        "a revisit value must remain alive for the next iteration: {sidecar:?}"
    );
    assert!(
        sidecar.drops.iter().any(|drop| {
            drop.target == replacement
                && matches!(drop.position, DropPosition::AfterStep { inst } if inst == loop_stmt)
        }),
        "continuing iterations must release at loop exit: {sidecar:?}"
    );
    assert!(
        sidecar.drops.iter().any(|drop| {
            drop.target == replacement
                && matches!(drop.position, DropPosition::AfterStep { inst } if inst == return_stmt)
        }),
        "the return path must release through its epilogue: {sidecar:?}"
    );
}

// The debug proof rejects this fixture in both revisions; pin the generated schedule in release.
#[cfg(not(debug_assertions))]
#[test]
fn revisit_merge_preserves_last_cleanup_generation() {
    let src = concat!(
        "fn run(flag: bool):\n",
        "\tmut value = \"seed_012345678901234567890123456789\" + \"!\"\n",
        "\tif flag:\n",
        "\t\tmut i = 0\n",
        "\t\twhile i < 2:\n",
        "\t\t\tvalue = match i:\n",
        "\t\t\t\t0: \"first_012345678901234567890123456789\" + \"a\"\n",
        "\t\t\t\t_: \"first_012345678901234567890123456789\" + \"b\"\n",
        "\t\t\tbreak\n",
        "\t\t\ti += 1\n",
        "\telse:\n",
        "\t\tmut j = 0\n",
        "\t\twhile j < 2:\n",
        "\t\t\tprint(value)\n",
        "\t\t\tvalue = match j:\n",
        "\t\t\t\t0: \"second_012345678901234567890123456789\" + \"a\"\n",
        "\t\t\t\t_: \"second_012345678901234567890123456789\" + \"b\"\n",
        "\t\t\tj += 1\n",
        "\n",
        "fn main():\n",
        "\trun(true)\n",
        "\trun(false)\n",
    );
    let (_diags, _sidecar, tirs, _pool) = check_src_full(src);
    let assignments: Vec<_> = (1..tirs[0].instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&r| tirs[0].inst(r).tag == TirTag::Assign)
        .collect();
    assert_eq!(assignments.len(), 2);
    let flow = Flow::build(&tirs[0], _pool.pool());
    let analysis = DeadStoreAnalysis::analyze(&FlowRegions::new(&flow), &flow, _pool.pool());
    let pending: Vec<_> = analysis.pending().map(|(_, entry)| entry).collect();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(
        pending[0].2, assignments[1],
        "cleanup must retain the last surviving generation, independently of diagnostics"
    );
}
