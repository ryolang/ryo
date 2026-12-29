use super::super::*;
use super::common::*;

#[test]
fn disjoint_aggregate_parameter_matches_keep_their_own_transfer_arms() {
    let src = "struct Person:\n\tname: str\n\nfn single(move person: Person) -> str:\n\treturn match true:\n\t\ttrue: person.name\n\t\tfalse: \"single fallback\"\n\nfn disjoint(move person: Person, choice: bool) -> str:\n\tif choice:\n\t\treturn match true:\n\t\t\ttrue: person.name\n\t\t\tfalse: \"then fallback\"\n\treturn match false:\n\t\ttrue: \"else fallback\"\n\t\tfalse: person.name\n\nfn local(choice: bool) -> str:\n\tperson = Person{name=\"local heap payload\" + \"!\"}\n\tif choice:\n\t\treturn match true:\n\t\t\ttrue: person.name\n\t\t\tfalse: \"local then fallback\"\n\treturn match false:\n\t\ttrue: \"local else fallback\"\n\t\tfalse: person.name\n\nfn main():\n\tprint(single(Person{name=\"single heap payload\" + \"!\"}) + \"\\n\")\n\tprint(disjoint(Person{name=\"then heap payload\" + \"!\"}, true) + \"\\n\")\n\tprint(disjoint(Person{name=\"else heap payload\" + \"!\"}, false) + \"\\n\")\n\tprint(local(true) + \"\\n\")\n\tprint(local(false) + \"\\n\")\n";
    let (diags, sidecar, tirs, _flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "disjoint aggregate matches must be valid: {diags:?}"
    );
    let pool = context.pool();
    for (name, matches) in [("single", 1), ("disjoint", 2), ("local", 2)] {
        let index = tirs
            .iter()
            .position(|tir| pool.str(tir.name) == name)
            .expect("control body");
        let cleanup = sidecar.function(tirs[index].decl).expect("control cleanup");
        if cfg!(debug_assertions) {
            assert_eq!(
                cleanup.validation_outcome(),
                ryo_core::ownership::ValidationOutcome::Complete,
                "{name} must preserve complete cleanup on both paths: {cleanup:?}"
            );
        }
        let actual_matches = (1..tirs[index].instructions.len() as u32)
            .map(TirRef::from_raw)
            .filter(|&r| tirs[index].inst(r).tag == TirTag::Match)
            .count();
        assert_eq!(actual_matches, matches, "{name} fixture match count");
    }

    #[cfg(debug_assertions)]
    {
        use super::super::cleanup_validation as cv;
        let index = tirs
            .iter()
            .position(|tir| pool.str(tir.name) == "disjoint")
            .expect("disjoint body");
        let tir = &tirs[index];
        let flow = &_flows[index];
        let cleanup = sidecar.function(tir.decl).expect("disjoint cleanup");
        let own = super::super::cleanup_validation::take_test_ownership(tir.name)
            .expect("captured disjoint ownership");
        let regions = FlowRegions::new(flow);
        let places = cv::TargetPlaces::build(&regions, flow, pool);
        let fire_points = ryo_core::flow::fire_points::FirePoints::new(flow);
        let events = cv::collect_events(&regions, &places, flow, &fire_points, cleanup, &own, pool);
        let param_home = flow.resolve(tir.params[0].id).expect("parameter home");
        let param_events = &events[&param_home];
        for match_inst in (1..tir.instructions.len() as u32)
            .map(TirRef::from_raw)
            .filter(|&r| tir.inst(r).tag == TirTag::Match)
        {
            let mut values = std::collections::HashSet::new();
            regions.collect(match_inst.into(), &mut values);
            let field = values
                .into_iter()
                .find(|&value| flow.values().inst(value).tag == TirTag::FieldAccess)
                .expect("aggregate arm field read");
            let arm_block = flow.step_block_of(field).expect("moving arm block");
            assert!(
                param_events.iter().any(|event| {
                    event.kind == cv::EventKind::TransferArm
                        && event.pos
                            == ryo_core::flow::DropPosition::AfterStep {
                                inst: match_inst.into(),
                            }
                        && event.point.block == arm_block
                }),
                "match {match_inst:?} must transfer in its own arm {arm_block:?}: {param_events:?}"
            );
        }
    }
}

#[test]
fn both_arms_yielding_one_move_parameter_have_transfer_events() {
    let src = "fn choose(move value: str, choice: bool) -> str:\n\treturn match choice:\n\t\ttrue: value\n\t\tfalse: value\n\nfn main():\n\tprint(choose(\"true heap payload\" + \"!\", true) + \"\\n\")\n\tprint(choose(\"false heap payload\" + \"!\", false) + \"\\n\")\n";
    let (diags, sidecar, tirs, _flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "both boolean outcomes must be valid: {diags:?}"
    );
    let _pool = context.pool();
    let tir = &tirs[0];
    let cleanup = sidecar.function(tir.decl).expect("match cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "both yielding arms must transfer the parameter: {cleanup:?}"
        );
    }

    #[cfg(debug_assertions)]
    {
        use super::super::cleanup_validation as cv;
        let flow = &_flows[0];
        let own = super::super::cleanup_validation::take_test_ownership(tir.name)
            .expect("captured match ownership");
        let regions = FlowRegions::new(flow);
        let places = cv::TargetPlaces::build(&regions, flow, _pool);
        let fire_points = ryo_core::flow::fire_points::FirePoints::new(flow);
        let events =
            cv::collect_events(&regions, &places, flow, &fire_points, cleanup, &own, _pool);
        let param_home = flow.resolve(tir.params[0].id).expect("parameter home");
        let arms: Vec<_> = events[&param_home]
            .iter()
            .filter(|event| event.kind == cv::EventKind::TransferArm)
            .map(|event| event.point.block)
            .collect();
        assert_eq!(
            arms.len(),
            2,
            "each yielding arm needs a transfer: {arms:?}"
        );
        assert_ne!(arms[0], arms[1], "the transfers must retain distinct arms");
    }
}

#[test]
fn nested_reseat_write_owner_survives_later_source_replacement() {
    let src = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn choose(move p: str, outer: bool, inner: bool):\n\tmut source = p\n\tmut destination = make(0)\n\tif outer:\n\t\tif inner:\n\t\t\tdestination = source\n\t\tsource = make(1)\n\nfn main():\n\tchoose(\"outer and inner\" + \"!\", true, true)\n\tchoose(\"outer without inner\" + \"!\", true, false)\n\tchoose(\"inner without outer\" + \"!\", false, true)\n\tchoose(\"neither branch\" + \"!\", false, false)\n";
    let (diags, sidecar, tirs, _flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "all outer/inner combinations must be valid: {diags:?}"
    );
    let pool = context.pool();
    let index = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "choose")
        .expect("choose body");
    let tir = &tirs[index];
    let cleanup = sidecar.function(tir.decl).expect("nested reseat cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "each dead destination must be released exactly once: {cleanup:?}"
        );
    }

    #[cfg(debug_assertions)]
    {
        let flow = &_flows[index];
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
        let destination_home = flow
            .local_of_decl(declaration("destination"))
            .expect("destination home");
        let source_home = flow
            .local_of_decl(declaration("source"))
            .expect("source home");
        let own = super::super::cleanup_validation::take_test_ownership(tir.name)
            .expect("captured nested ownership");
        let reseats: Vec<_> = own
            .reseat_drops
            .iter()
            .filter(|reseat| reseat.home == destination_home)
            .collect();
        assert!(!reseats.is_empty(), "destination reseat records");
        assert!(
            reseats
                .iter()
                .any(|reseat| reseat.reseat_owners.contains(&Owner(destination_home))),
            "the write must record its actual destination owner: {reseats:?}"
        );
        assert!(
            reseats
                .iter()
                .all(|reseat| !reseat.reseat_owners.contains(&Owner(source_home))),
            "a later source replacement must not rewrite any recorded owner: {reseats:?}"
        );
    }
}
