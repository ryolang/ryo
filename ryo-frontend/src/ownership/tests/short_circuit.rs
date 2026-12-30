use super::super::*;
use super::common::*;
use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};
use ryo_core::flow::{DropPosition, ValueId};

fn assert_rhs_move_cleanup(tag: TirTag, parameter: bool) {
    let operator = match tag {
        TirTag::BoolAnd => "and",
        TirTag::BoolOr => "or",
        _ => unreachable!("short-circuit operator"),
    };
    let signature = if parameter {
        "choice: bool, move owned: str"
    } else {
        "choice: bool"
    };
    let declaration = if parameter {
        ""
    } else {
        "\towned = \"local heap payload that needs cleanup\" + \"!\"\n"
    };
    let src = format!(
        "fn consume(move value: str) -> bool:\n\treturn true\n\nfn run({signature}) -> bool:\n{declaration}\treturn choice {operator} consume(owned)\n"
    );
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(&src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "natural {operator} RHS move must be valid: {diags:?}"
    );
    let pool = context.pool();
    let run = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "run")
        .expect("run body");
    let tir = &tirs[run];
    let flow = &flows[run];
    let cleanup = sidecar.function(tir.decl).expect("run cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "retained and transferred paths must both have complete cleanup: {cleanup:?}"
        );
    }
    let bool_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == tag)
        .expect("short-circuit instruction");
    let consume = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| {
            tir.inst(r).tag == TirTag::Call
                && tir.call_view(r).name == pool.find_str("consume").unwrap()
        })
        .expect("RHS consuming call");
    assert!(
        cleanup
            .transfers
            .iter()
            .any(|transfer| transfer.site == ValueId::from_tir(consume)),
        "the RHS must transfer the source generation: {:?}",
        cleanup.transfers
    );
    let join = flow.step_block_of(bool_inst).expect("short-circuit join");
    let split = flow
        .predecessors(join)
        .iter()
        .copied()
        .find(|&block| flow.successors(block).len() > 1)
        .expect("retained short-circuit predecessor");
    let (home, generation) = if parameter {
        (
            flow.resolve(tir.params[1].id).expect("parameter home"),
            ValueId::param(1),
        )
    } else {
        let declaration = (1..tir.instructions.len() as u32)
            .map(TirRef::from_raw)
            .find(|&r| tir.inst(r).tag == TirTag::VarDecl)
            .expect("local declaration");
        (
            flow.local_of_decl(declaration).expect("local home"),
            ValueId::from_tir(tir.var_decl_view(declaration).initializer),
        )
    };
    let analysis =
        ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("short-circuit seat analysis");
    let plan = CleanupPlan::resolve(flow, cleanup, pool).expect("short-circuit cleanup plan");
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| release.storage == ReleaseStorage::Binding(home))
        .collect();
    assert_eq!(
        releases.len(),
        1,
        "only the retained edge may release the source home: {:?}",
        plan.releases
    );
    assert_eq!(
        releases[0].position,
        DropPosition::AfterEdge {
            from: split,
            to: join,
        },
        "the release must stay on the retained edge"
    );
    let released = analysis
        .release_generations_at(releases[0].point, home, &cleanup.drops[releases[0].drop])
        .expect("retained generation");
    assert!(
        released.contains(&generation),
        "the retained edge must release exactly the source generation: {released:?}"
    );
}

#[test]
fn local_bool_and_rhs_move_releases_only_retained_edge() {
    assert_rhs_move_cleanup(TirTag::BoolAnd, false);
}

#[test]
fn local_bool_or_rhs_move_releases_only_retained_edge() {
    assert_rhs_move_cleanup(TirTag::BoolOr, false);
}

#[test]
fn parameter_bool_and_rhs_move_releases_only_retained_edge() {
    assert_rhs_move_cleanup(TirTag::BoolAnd, true);
}

#[test]
fn parameter_bool_or_rhs_move_releases_only_retained_edge() {
    assert_rhs_move_cleanup(TirTag::BoolOr, true);
}

#[test]
fn mutually_exclusive_rhs_moves_release_each_retained_edge() {
    let src = "fn consume(move value: str) -> bool:\n\treturn true\n\nfn run(choice: bool, left: bool, right: bool):\n\ts = \"heap payload that needs cleanup\" + \"!\"\n\tmut result = false\n\tif choice:\n\t\tresult = left and consume(s)\n\telse:\n\t\tresult = right and consume(s)\n\tprint(result)\n\nfn main():\n\trun(true, false, false)\n\trun(false, false, false)\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "mutually exclusive RHS moves must be valid: {diags:?}"
    );
    let pool = context.pool();
    let run = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "run")
        .expect("run body");
    let tir = &tirs[run];
    let flow = &flows[run];
    let cleanup = sidecar.function(tir.decl).expect("run cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "both retained paths must have complete cleanup: {cleanup:?}"
        );
    }
    let declaration = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::VarDecl)
        .expect("source declaration");
    let home = flow.local_of_decl(declaration).expect("source home");
    let generation = ValueId::from_tir(tir.var_decl_view(declaration).initializer);
    let analysis =
        ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("short-circuit seat analysis");
    let plan = CleanupPlan::resolve(flow, cleanup, pool).expect("short-circuit cleanup plan");
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| release.storage == ReleaseStorage::Binding(home))
        .collect();
    assert_eq!(
        releases.len(),
        2,
        "each retained path needs exactly one home release: {:?}",
        plan.releases
    );
    let bool_insts: Vec<_> = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&r| tir.inst(r).tag == TirTag::BoolAnd)
        .collect();
    assert_eq!(bool_insts.len(), 2, "the fixture needs both short circuits");
    for bool_inst in bool_insts {
        let join = flow.step_block_of(bool_inst).expect("short-circuit join");
        let split = flow
            .predecessors(join)
            .iter()
            .copied()
            .find(|&block| flow.successors(block).len() > 1)
            .expect("retained predecessor");
        let release = releases
            .iter()
            .find(|release| {
                release.position
                    == (DropPosition::AfterEdge {
                        from: split,
                        to: join,
                    })
            })
            .expect("exact release on this retained edge");
        let released = analysis
            .release_generations_at(release.point, home, &cleanup.drops[release.drop])
            .expect("retained generation");
        assert!(
            released.contains(&generation),
            "the retained edge must release the source generation: {released:?}"
        );
    }
}
