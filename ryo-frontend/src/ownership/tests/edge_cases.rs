use super::super::cleanup_validation as cv;
use super::super::*;
use super::cleanup_validation::{path_check_harness, reassign_orders_for};
use super::common::*;

struct EdgeFixture {
    tirs: Vec<Tir>,
    context: ryo_core::compilation::CompilationContext,
    flow: Flow,
    own: Ownership,
    sc: FunctionSidecar,
    declaration: ryo_core::tir::TirRef,
    home: ryo_core::flow::PlaceId,
    from: ryo_core::flow::BlockId,
    successors: Vec<ryo_core::flow::BlockId>,
}

fn edge_fixture() -> EdgeFixture {
    let src = "fn run(choice: bool):\n\towned = \"original heap payload that needs cleanup\" + \"!\"\n\tif choice:\n\t\t0\n\telse:\n\t\t0\n\nfn main():\n\trun(false)\n\trun(true)\n";
    let (tirs, context, _main, flow, own, mut sc) = path_check_harness(src, "run");
    let tir = &tirs[0];
    let declaration = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::VarDecl)
        .expect("owned declaration");
    let if_stmt = (1..tir.instructions.len() as u32)
        .map(ryo_core::tir::TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::IfStmt)
        .expect("if statement");
    let home = flow.local_of_decl(declaration).expect("owned home");
    let from = flow.term_block_of(if_stmt).expect("if branch");
    let successors = flow.successors(from).to_vec();
    sc.drops.clear();
    for &to in &successors {
        sc.drops.push(DropOp {
            position: DropPosition::AfterEdge { from, to },
            target: declaration.into(),
            binding: Some(home),
            span: ryo_core::span::Span::EMPTY,
        });
    }
    sc.drops.push(sc.drops[0]);
    sc.seal();
    EdgeFixture {
        tirs,
        context,
        flow,
        own,
        sc,
        declaration,
        home,
        from,
        successors,
    }
}

#[test]
fn path_checks_reject_missing_successor_edge_release() {
    let EdgeFixture {
        tirs,
        context,
        flow,
        own,
        mut sc,
        ..
    } = edge_fixture();
    let pool = context.pool();
    sc.drops.truncate(1);
    sc.seal();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cv::validate_cleanup(
            &FlowRegions::new(&flow),
            &flow,
            pool,
            &own,
            &sc,
            &reassign_orders_for(&tirs[0], &flow, &sc),
            true,
        );
    }));
    assert!(
        result.is_err(),
        "one edge release must not prove coverage on the other successor"
    );
}

#[test]
fn path_checks_reject_mixed_block_and_edge_release() {
    let EdgeFixture {
        tirs,
        context,
        flow,
        own,
        mut sc,
        declaration,
        home,
        from,
        successors,
        ..
    } = edge_fixture();
    let pool = context.pool();
    sc.drops.clear();
    sc.drops.push(DropOp {
        position: DropPosition::AfterStep {
            inst: declaration.into(),
        },
        target: declaration.into(),
        binding: Some(home),
        span: ryo_core::span::Span::EMPTY,
    });
    sc.drops.push(DropOp {
        position: DropPosition::AfterEdge {
            from,
            to: successors[0],
        },
        target: declaration.into(),
        binding: Some(home),
        span: ryo_core::span::Span::EMPTY,
    });
    sc.seal();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cv::validate_cleanup(
            &FlowRegions::new(&flow),
            &flow,
            pool,
            &own,
            &sc,
            &reassign_orders_for(&tirs[0], &flow, &sc),
            true,
        );
    }));
    assert!(
        result.is_err(),
        "an in-block release and an AfterEdge release are distinct events"
    );
}

#[test]
fn aliased_binding_less_releases_share_generation_identity() {
    let (diags, mut sidecar, tirs, flows, context) =
        check_src_full_with_flows("fn f(move p: str):\n\ts = p\n\tprint(s)\n");
    assert!(diags.is_empty(), "clean program; got {diags:?}");
    let pool = context.pool();
    let mut sc = take_function_sidecar(&mut sidecar, tirs[0].decl);
    let flow = flows[0].clone();
    let places = cv::TargetPlaces::build(&FlowRegions::new(&flow), &flow, pool);
    let refs: Vec<ValueId> = (1..tirs[0].instructions.len() as u32)
        .map(ValueId::from_raw)
        .collect();
    let mut pair = None;
    'outer: for (a, &first) in refs.iter().enumerate() {
        for &second in &refs[a + 1..] {
            if places.place(&flow, first).is_some()
                && places.place(&flow, first) == places.place(&flow, second)
            {
                pair = Some((first, second));
                break 'outer;
            }
        }
    }
    let (first, second) = pair.expect("two instructions aliasing one home");
    let position = sc.drops[0].position;
    let span = sc.drops[0].span;
    sc.drops.clear();
    for target in [first, second] {
        sc.drops.push(DropOp {
            position,
            target,
            binding: None,
            span,
        });
    }
    sc.seal();
    let home = places.place(&flow, first).expect("aliased home");
    let fire_points = ryo_core::flow::fire_points::FirePoints::new(&flow);
    let point = match fire_points.resolve(position) {
        ryo_core::flow::fire_points::FireVerdict::Resolved(point) => point,
        other => panic!("alias position must resolve exactly: {other:?}"),
    };
    let plan = ryo_core::flow::cleanup::CleanupPlan {
        releases: [first, second]
            .into_iter()
            .enumerate()
            .map(|(drop, _)| ryo_core::flow::cleanup::PlannedRelease {
                drop,
                position,
                point,
                storage: ryo_core::flow::cleanup::ReleaseStorage::Binding(home),
            })
            .collect(),
        payloads: vec![None, None],
    };
    let events = cv::collect_events_with_plan(
        &FlowRegions::new(&flow),
        &places,
        &flow,
        &fire_points,
        &sc,
        &plan,
        &cv::take_test_ownership(tirs[0].name).expect("captured ownership"),
    );
    let generations: Vec<_> = events
        .values()
        .flatten()
        .filter(|event| event.target == first || event.target == second)
        .map(|event| event.generation.clone())
        .collect();
    assert_eq!(
        generations.len(),
        2,
        "both aliased releases must be planned"
    );
    assert_eq!(
        generations[0], generations[1],
        "binding-less aliases must share one home generation identity: {generations:?}"
    );
    assert!(
        generations[0].is_some(),
        "the shared home must be canonical"
    );
}
