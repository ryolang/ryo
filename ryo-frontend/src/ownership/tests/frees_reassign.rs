use super::super::*;
use super::common::*;
use ryo_core::flow::DropPosition;

#[test]
fn complete_reassign_index_supports_current_home_cleanup_in_all_modes() {
    let src = r#"fn take(move value: str):
	print(value)
fn main():
	mut s = "a" + "b"
	take(s)
	s = "c" + "d"
	s = "e" + "f"
"#;
    let (diags, mut sidecar, tirs, context) = check_src_full(src);
    let pool = context.pool();
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "expected no errors: {diags:?}"
    );
    let main = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "main")
        .expect("main TIR");
    let tir = &tirs[main];
    let sc = take_function_sidecar(&mut sidecar, tirs[main].decl);
    let flow = build_flow(tir, pool);
    let reseats: Vec<ValueId> = sc
        .assign_binding
        .iter()
        .enumerate()
        .filter(|(slot, bound)| {
            bound.is_some() && tir.inst(TirRef::from_raw(*slot as u32)).tag == TirTag::Assign
        })
        .map(|(slot, _)| ValueId::from_raw(slot as u32))
        .collect();
    assert_eq!(reseats.len(), 2, "fixture must contain both reseats");
    let binding = sc.assign_binding[reseats[0].index()].expect("reseat binding");
    assert_eq!(sc.assign_binding[reseats[1].index()], Some(binding));
    assert!(sc.free_on_reassign[reseats[0].index()].is_none());
    assert!(sc.free_on_reassign[reseats[1].index()].is_some());
    let order: Vec<u32> = (0..tir.instructions.len() as u32)
        .map(|i| {
            if i == 0 {
                0
            } else {
                flow.order_of(TirRef::from_raw(i)).unwrap_or(0)
            }
        })
        .collect();
    let (complete, displacement, _, _) = binding_value_maps(&FlowRegions::new(&flow), &sc, &order);

    assert_eq!(
        complete.get(&binding).map(Vec::as_slice),
        Some(reseats.as_slice()),
        "current-home cleanup needs every reseat in every build mode"
    );
    assert_eq!(
        displacement.get(&binding).map(Vec::as_slice),
        Some(&reseats[1..]),
        "release cleanup still needs the displacing reseat"
    );
}

#[test]
fn match_completion_anchor_follows_arm_reassignment() {
    let src = "fn choose(choice: bool):\n\tmut source = \"original heap payload that needs cleanup\" + \"!\"\n\tmatch choice:\n\t\ttrue:\n\t\t\tsource = \"replacement heap payload that needs cleanup\" + \"?\"\n\t\t\tprint(source)\n\t\tfalse:\n\t\t\tprint(source)\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "match reassignment must be valid: {diags:?}"
    );
    let pool = context.pool();
    let tir = &tirs[0];
    let flow = &flows[0];
    let cleanup = sidecar.function(tir.decl).expect("match cleanup");
    let match_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Match)
        .expect("match statement");
    let assignment = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Assign)
        .expect("arm assignment");
    let order: Vec<u32> = (0..tir.instructions.len() as u32)
        .map(|i| {
            if i == 0 {
                0
            } else {
                flow.order_of(TirRef::from_raw(i)).unwrap_or(0)
            }
        })
        .collect();
    assert!(
        anchored_after(
            &FlowRegions::new(flow),
            &order,
            ValueId::from_tir(match_inst),
            ValueId::from_tir(assignment),
        ),
        "match completion must compare after the arm assignment"
    );
    let declaration = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::VarDecl)
        .expect("source declaration");
    let home = flow.local_of_decl(declaration).expect("source home");
    let replacement = tir.assign_view(assignment).value;
    let analysis = ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("seat analysis");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("match cleanup plan");
    let covered = plan.releases.iter().any(|release| {
        let drop = &cleanup.drops[release.drop];
        drop.binding == Some(home)
            && analysis
                .release_generations_at(release.point, home, drop)
                .is_ok_and(|generations| generations.contains(&ValueId::from_tir(replacement)))
    });
    assert!(
        covered,
        "current-home cleanup must cover the arm replacement: {:?}",
        cleanup.drops
    );
}

#[test]
fn conditional_move_then_dead_reseat_has_one_cleanup_per_path() {
    let src = r#"fn take(move value: str):
	print(value)
fn run(flag: bool):
	mut s = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" + "b"
	if flag:
		take(s)
		s = "cccccccccccccccccccccccccccccccccccccccc" + "d"
	print("end")
"#;
    let (diags, mut sidecar, tirs, mut context) = check_src_full(src);
    let pool = context.pool_mut();
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "expected no errors: {diags:?}"
    );
    let run = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "run")
        .expect("run TIR");
    let tir = &tirs[run];
    let sc = take_function_sidecar(&mut sidecar, tirs[run].decl);
    let s = pool.intern_str("s");
    let mut pre_owner = None;
    let mut reseat = None;
    let mut if_stmt = None;
    for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
        let r = TirRef::from_raw(index as u32);
        match inst.tag {
            TirTag::VarDecl if tir.binding_name(tir.var_decl_view(r).id) == s => {
                pre_owner = Some(tir.var_decl_view(r).initializer);
            }
            TirTag::Assign if tir.binding_name(tir.assign_view(r).id) == s => reseat = Some(r),
            TirTag::IfStmt => if_stmt = Some(r),
            _ => {}
        }
    }
    let pre_owner = pre_owner.expect("pre-branch owner");
    let reseat = reseat.expect("conditional reseat");
    let if_stmt = if_stmt.expect("if statement");
    let new_owner = tir.assign_view(reseat).value;
    assert!(sc.free_on_reassign[reseat.index()].is_none());

    let untouched_releases: Vec<_> = sc
        .drops
        .iter()
        .filter(|drop| {
            drop.target == pre_owner && matches!(drop.position, DropPosition::PreTerminator { .. })
        })
        .collect();
    assert_eq!(
        untouched_releases.len(),
        1,
        "the untouched path must release the original exactly once: {:?}",
        sc.drops
    );
    assert!(sc.drops.iter().any(|drop| {
        drop.target == new_owner
            && drop.position
                == ryo_core::flow::DropPosition::AfterStep {
                    inst: ValueId::from_tir(reseat),
                }
    }));
    assert!(
        !sc.drops.iter().any(|drop| {
            drop.target == pre_owner
                && drop.position
                    == ryo_core::flow::DropPosition::AfterStep {
                        inst: ValueId::from_tir(if_stmt),
                    }
        }),
        "the untouched-path drop and the reseat-path cleanup cover every path; an exit free would release the reseated slot twice"
    );
}

#[test]
fn loop_carried_struct_reassign_pre_owner_not_double_freed() {
    // `mut child = f(); while c: child = g()` with child never read
    // after the loop (the natural do-while parser-loop shape): the
    // pre-reassign owner's last-use Free must be suppressed — the
    // reassign-Free releases it at the first displacing store, and the
    // loop-exit Free of the reseated value (codegen redirects it to
    // the binding's home slot) releases the final buffer. Pre-fix the
    // owner was scheduled BOTH a last-use Free and the reassign-Free,
    // and the return epilogue double-freed the final value through the
    // same home slot — natural do-while parser loops (a JSON
    // parse_array) SIGABRT'd on exactly this composition.
    let src = r#"
struct P:
	text: str
	next: int

fn make(x: int) -> P:
	return P{text=int_to_str(x) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", next=x}

fn main():
	mut i = 0
	mut child = make(1)
	while i < 2:
		child = make(2)
		i += 1
	print("done")
"#;
    let (diags, mut sidecar, tirs, mut context) = check_src_full(src);
    let pool = context.pool_mut();
    assert!(
        diags
            .iter()
            .all(|d| d.severity != ryo_core::diag::Severity::Error),
        "expected no errors: {diags:?}"
    );
    let idx = tirs
        .iter()
        .position(|t| pool.str(t.name) == "main")
        .unwrap();
    let tir = &tirs[idx];
    let sc = take_function_sidecar(&mut sidecar, tirs[idx].decl);

    let child = pool.intern_str("child");
    let mut pre_owner = None;
    let mut in_loop_value = None;
    let mut assign_ref = None;
    for (r, inst) in tir.instructions.iter().enumerate().skip(1) {
        let rr = TirRef::from_raw(r as u32);
        match inst.tag {
            TirTag::VarDecl => {
                let v = tir.var_decl_view(rr);
                if tir.binding_name(v.id) == child {
                    pre_owner = Some(v.initializer);
                }
            }
            TirTag::Assign => {
                let v = tir.assign_view(rr);
                if tir.binding_name(v.id) == child {
                    assign_ref = Some(rr);
                    in_loop_value = Some(v.value);
                }
            }
            _ => {}
        }
    }
    let pre_owner = pre_owner.expect("child decl found");
    let in_loop_value = in_loop_value.expect("child reassign found");
    let assign_ref = assign_ref.expect("child assign found");

    // Displacement coverage exists.
    assert_eq!(
        sc.free_on_reassign[assign_ref.index()],
        Some(ValueId::from_tir(pre_owner)),
        "reassign-Free must release the pre-reassign owner"
    );
    // The pre-reassign owner has NO scheduled Free: its only release
    // is the reassign-Free (loop ran) or the loop-exit slot redirect
    // (zero iterations) — never both, never a last-use Free anchored
    // before the reassign.
    assert!(
        !sc.drops.iter().any(|fp| fp.target == pre_owner),
        "pre-reassign owner must not be in free_schedule: {:?}",
        sc.drops
    );
    // The final buffer gets exactly one release: the loop-exit Free of
    // the reseated value (redirected to the home slot by codegen).
    let final_frees = sc
        .drops
        .iter()
        .filter(|fp| fp.target == in_loop_value)
        .count();
    assert_eq!(
        final_frees, 1,
        "reseated value must be freed exactly once: {:?}",
        sc.drops
    );
}

#[test]
fn shadowed_binding_reassign_does_not_suppress_outer_owner_free() {
    // A same-named shadow is a DIFFERENT binding: its reassigns must
    // not enter the outer binding's reassign set. Pre-fix the
    // anchor-order suppression grouped reassigns by name, so the
    // shadow's `x = "s1"` — anchored after the outer owner's last use —
    // suppressed the outer owner's only surviving Free. The outer
    // buffer then leaked on every run (the `if false:` reassign-Free
    // never fires to release it).
    let src = "fn main():\n\tmut x = \"outer_a\"\n\tif false:\n\t\tx = \"outer_b\"\n\tprint(x)\n\tif true:\n\t\tmut x = \"s0\"\n\t\tx = \"s1\"\n\tprint(\"end\")\n";
    let (diags, mut sidecar, tirs, mut context) = check_src_full(src);
    let pool = context.pool_mut();
    assert!(
        diags
            .iter()
            .all(|d| d.severity != ryo_core::diag::Severity::Error),
        "expected no errors: {diags:?}"
    );
    let idx = tirs
        .iter()
        .position(|t| pool.str(t.name) == "main")
        .unwrap();
    let tir = &tirs[idx];
    let sc = take_function_sidecar(&mut sidecar, tirs[idx].decl);

    let x = pool.intern_str("x");
    let mut outer_init = None;
    for (r, inst) in tir.instructions.iter().enumerate().skip(1) {
        if inst.tag == TirTag::VarDecl {
            let v = tir.var_decl_view(TirRef::from_raw(r as u32));
            if tir.binding_name(v.id) == x && outer_init.is_none() {
                outer_init = Some(v.initializer);
            }
        }
    }
    let outer_init = outer_init.expect("outer decl found");
    // free_on_reassign covers the taken path only; a scheduled Free
    // must cover the not-taken path. Pre-fix there was none.
    assert!(
        sc.drops.iter().any(|fp| fp.target == outer_init),
        "outer owner must have a scheduled Free (the shadow's reassign \
         must not suppress it): {:?}",
        sc.drops
    );
}

#[test]
fn sibling_scope_bindings_do_not_share_reassign_sets() {
    // Same failure mode without shadowing: two sibling scopes declare
    // their own `x`. An arm's reassign must not count toward the other
    // arm's binding suppression set.
    let src = "fn main():\n\tif true:\n\t\tmut x = \"a1\"\n\t\tx = \"a2\"\n\telse:\n\t\tmut x = \"b1\"\n\t\tx = \"b2\"\n\tprint(1)\n";
    let (diags, mut sidecar, tirs, mut context) = check_src_full(src);
    let pool = context.pool_mut();
    assert!(
        diags
            .iter()
            .all(|d| d.severity != ryo_core::diag::Severity::Error),
        "expected no errors: {diags:?}"
    );
    let idx = tirs
        .iter()
        .position(|t| pool.str(t.name) == "main")
        .unwrap();
    let tir = &tirs[idx];
    let sc = take_function_sidecar(&mut sidecar, tirs[idx].decl);

    // Every arm value must be released exactly through the machinery
    // (reassign-Free or a scheduled Free); in particular the b-arm's
    // values must not be dropped from scheduling by the a-arm's
    // same-name reassigns.
    let x = pool.intern_str("x");
    let mut values = Vec::new();
    for (r, inst) in tir.instructions.iter().enumerate().skip(1) {
        if inst.tag == TirTag::VarDecl {
            let v = tir.var_decl_view(TirRef::from_raw(r as u32));
            if tir.binding_name(v.id) == x {
                values.push(v.initializer);
            }
        }
    }
    assert_eq!(values.len(), 2, "two sibling bindings of x");
    for v in values {
        let freed = sc.drops.iter().any(|fp| fp.target == v)
            || sc.free_on_reassign.contains(&Some(ValueId::from_tir(v)));
        assert!(
            freed,
            "sibling binding value {v:?} must be freed: {:?}",
            sc.drops
        );
    }
}

#[test]
fn early_return_after_loop_carried_reassign_keeps_outer_epilogue_free() {
    // `while ...: s = g(); ...; if n > 1: return s; return s + "!"` —
    // a Free anchored at the INNER return must not count as covering
    // the OUTER return's epilogue Free for the same binding:
    // `collect_jump_path` marks a non-containing loop's whole subtree
    // on-path, but codegen cannot sweep after a terminator, so an
    // inner-return-anchored Free never fires on the outer return's
    // path. When the binding-covering check accepted it, the epilogue
    // Free was suppressed and codegen's leak-direction assert tripped
    // ("frees anchored to unmaterialized instructions were dropped").
    let src = r#"
fn make(x: int) -> str:
	return int_to_str(x) + "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

fn f(n: int) -> str:
	mut s = make(0)
	mut i = 0
	while i < n:
		s = make(1)
		i += 1
	if n > 1:
		return s
	return s + "!"

fn main():
	print(f(3))
"#;
    let (diags, mut sidecar, tirs, mut context) = check_src_full(src);
    let pool = context.pool_mut();
    assert!(
        diags
            .iter()
            .all(|d| d.severity != ryo_core::diag::Severity::Error),
        "expected no errors: {diags:?}"
    );
    let idx = tirs.iter().position(|t| pool.str(t.name) == "f").unwrap();
    let tir = &tirs[idx];
    let sc = take_function_sidecar(&mut sidecar, tirs[idx].decl);

    let mut outer_return = None;
    let mut inner_return = None;
    for (r, inst) in tir.instructions.iter().enumerate().skip(1) {
        if inst.tag == TirTag::Return {
            let rr = TirRef::from_raw(r as u32);
            match inner_return {
                None => inner_return = Some(rr),
                _ => outer_return = Some(rr),
            }
        }
    }
    let outer_return = outer_return.expect("two returns (inner if-arm, outer fallthrough)");
    let s = pool.intern_str("s");
    let outer_epilogue = sc.drops.iter().any(|fp| {
        fp.position.anchor_inst().unwrap() == outer_return
            && (tir.instructions[fp.target.index()].tag == TirTag::Call
                || tir.instructions[fp.target.index()].tag == TirTag::Var)
            && {
                // the free targets a value of `s` (decl init or reassign value)
                let mut found = false;
                for (rr2, inst) in tir.instructions.iter().enumerate().skip(1) {
                    let t2 = TirRef::from_raw(rr2 as u32);
                    match inst.tag {
                        TirTag::VarDecl => {
                            let v = tir.var_decl_view(t2);
                            if tir.binding_name(v.id) == s && v.initializer == fp.target {
                                found = true;
                            }
                        }
                        TirTag::Assign => {
                            let v = tir.assign_view(t2);
                            if tir.binding_name(v.id) == s && v.value == fp.target {
                                found = true;
                            }
                        }
                        _ => {}
                    }
                }
                found
            }
    });
    assert!(
        outer_epilogue,
        "the outer return's epilogue Free for `s` must survive \
         (inner-return-anchored frees do not cover it): {:?}",
        sc.drops
    );
    let _ = inner_return;
}

#[test]
fn move_and_reassign_preserve_distinct_allocation_homes() {
    let src = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn choose(choice: bool):\n\tmut x = make(0)\n\tif choice:\n\t\ty = x\n\t\tx = make(1)\n\t\tprint(x)\n\t\tprint(y)\n\nfn main():\n\tchoose(true)\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "move and replacement must preserve both allocations: {diags:?}"
    );
    let pool = context.pool();
    let tir = &tirs[1];
    let flow = &flows[1];
    let cleanup = sidecar.function(tir.decl).expect("move/reassign cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "each allocation must be released exactly once: {cleanup:?}"
        );
    }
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
    let x_home = flow.local_of_decl(declaration("x")).expect("x home");
    let y_home = flow.local_of_decl(declaration("y")).expect("y home");
    let original = tir.var_decl_view(declaration("x")).initializer;
    let replacement = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Assign)
        .map(|r| tir.assign_view(r).value)
        .expect("replacement");
    let analysis =
        ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("move/reassign seat analysis");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("move/reassign cleanup plan");
    for (target, home) in [(original, y_home), (replacement, x_home)] {
        let target = ValueId::from_tir(target);
        let releases: Vec<_> = plan
            .releases
            .iter()
            .filter(|release| {
                release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
                    && analysis
                        .release_generations_at(release.point, home, &cleanup.drops[release.drop])
                        .is_ok_and(|generations| generations.contains(&target))
            })
            .collect();
        assert_eq!(
            releases.len(),
            1,
            "{target:?} must have one release through {home:?} on its live path: {releases:?}"
        );
    }
}

#[test]
fn conditional_loop_return_releases_previous_iteration_home() {
    let src = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn run(n: int):\n\tmut s = make(0)\n\tmut i = 0\n\twhile i < n:\n\t\tif i == 1:\n\t\t\treturn\n\t\ts = make(i)\n\t\tprint(s)\n\t\ti += 1\n\nfn main():\n\trun(2)\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "the early loop return must preserve current-home cleanup: {diags:?}"
    );
    let pool = context.pool();
    let tir = &tirs[1];
    let flow = &flows[1];
    let cleanup = sidecar.function(tir.decl).expect("loop return cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "the previous iteration must be released exactly once: {cleanup:?}"
        );
    }
    let declaration = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::VarDecl)
        .expect("outer binding declaration");
    let home = flow.local_of_decl(declaration).expect("outer home");
    let replacement = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::Assign)
        .map(|r| tir.assign_view(r).value)
        .expect("loop replacement");
    let return_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::ReturnVoid)
        .expect("early return");
    let return_block = flow
        .term_block_of(ValueId::from_tir(return_inst))
        .expect("return block");
    let analysis =
        ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("loop return seat analysis");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("loop return cleanup plan");
    let covered = plan.releases.iter().any(|release| {
        release.point.block == return_block && {
            let drop = &cleanup.drops[release.drop];
            drop.binding == Some(home)
                && analysis
                    .release_generations_at(release.point, home, drop)
                    .is_ok_and(|generations| generations.contains(&ValueId::from_tir(replacement)))
        }
    });
    assert!(
        covered,
        "the early return must release the previous iteration's replacement through its current home: {:?}",
        plan.releases
    );
}

#[test]
fn self_assignment_preserves_home_generation_through_last_use() {
    let sources = [
        "fn main():\n\tmut s: str = int_to_str(42)\n\ts = s\n\tprint(s)\n",
        "struct Person:\n\tname: str\n\nfn main():\n\tmut p = Person{name=int_to_str(42)}\n\tp = p\n\tprint(p.name)\n",
    ];
    for src in sources {
        let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
        assert!(
            diags
                .iter()
                .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
            "self-assignment must be valid: {diags:?}"
        );
        let pool = context.pool();
        let tir = &tirs[0];
        let flow = flows[0].clone();
        let cleanup = sidecar.function(tir.decl).expect("main cleanup");
        let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, pool)
            .expect("self-assignment cleanup must resolve");
        let home = flow
            .steps
            .iter()
            .find_map(|step| step.facts.write.map(|write| write.place))
            .expect("self-assigned home");
        assert!(
            plan.releases.iter().any(|release| {
                release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
            }),
            "the last-use release must select the self-assigned home: {:?}",
            plan.releases
        );
    }
}

#[test]
fn unchanged_sibling_arms_each_release_original_generation() {
    let control = "fn take(move value: str):\n\tprint(value)\n\nfn finish(choice: int):\n\tmut owned = int_to_str(42) + \" original payload that needs heap storage\"\n\tif choice == 0:\n\t\towned = int_to_str(7) + \" replacement payload that needs heap storage\"\n\t\ttake(owned)\n\telse:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0)\n\tfinish(1)\n";
    let siblings = "fn take(move value: str):\n\tprint(value)\n\nfn finish(choice: int):\n\tmut owned = int_to_str(42) + \" original payload that needs heap storage\"\n\tif choice == 0:\n\t\towned = int_to_str(7) + \" replacement payload that needs heap storage\"\n\t\ttake(owned)\n\telif choice == 1:\n\t\tprint(owned)\n\telse:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0)\n\tfinish(1)\n\tfinish(2)\n";
    for (src, expected_original_releases) in [(control, 1), (siblings, 2)] {
        let (diags, sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
        assert!(
            diags
                .iter()
                .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
            "unchanged sibling reads must be valid: {diags:?}"
        );
        let pool = context.pool_mut();
        let finish = tirs
            .iter()
            .find(|tir| pool.str(tir.name) == "finish")
            .expect("finish body");
        let cleanup = sidecar.function(finish.decl).expect("finish cleanup");
        if cfg!(debug_assertions) {
            assert_eq!(
                cleanup.validation_outcome(),
                ryo_core::ownership::ValidationOutcome::Complete,
                "every unchanged path needs exactly one original release: {cleanup:?}"
            );
        }
        let flow = flows[tirs
            .iter()
            .position(|candidate| candidate.decl == finish.decl)
            .expect("finish Flow")]
        .clone();
        let owned_name = pool.intern_str("owned");
        let (declaration, original, replacement) = (1..finish.instructions.len() as u32)
            .map(TirRef::from_raw)
            .find_map(|value| {
                if finish.inst(value).tag == TirTag::VarDecl {
                    let view = finish.var_decl_view(value);
                    (finish.binding_name(view.id) == owned_name).then_some((
                        value,
                        view.initializer,
                        view.initializer,
                    ))
                } else {
                    None
                }
            })
            .map(|(declaration, original, _)| {
                let replacement = (1..finish.instructions.len() as u32)
                    .map(TirRef::from_raw)
                    .find(|&value| finish.inst(value).tag == TirTag::Assign)
                    .map(|value| finish.assign_view(value).value)
                    .expect("replacement assignment");
                (declaration, original, replacement)
            })
            .expect("owned declaration");
        let home = flow.local_of_decl(declaration).expect("owned home");
        let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, pool)
            .expect("unchanged-arm cleanup must resolve");
        let original_releases: Vec<_> = plan
            .releases
            .iter()
            .filter(|release| {
                (cleanup.drops[release.drop].target == original
                    || cleanup.drops[release.drop].target == declaration)
                    && release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
            })
            .collect();
        assert_eq!(
            original_releases.len(),
            expected_original_releases,
            "each unchanged arm needs one original release: {:?}",
            plan.releases
        );
        let distinct_points: std::collections::BTreeSet<_> = original_releases
            .iter()
            .map(|release| release.point)
            .collect();
        assert_eq!(distinct_points.len(), expected_original_releases);
        assert!(
            !plan
                .releases
                .iter()
                .any(|release| cleanup.drops[release.drop].target == replacement),
            "the moved replacement must transfer to `take`, not release in `finish`: {:?}",
            plan.releases
        );
    }
}

#[test]
fn repeated_reseats_release_each_generation_once_per_path() {
    let src = "fn take(move value: str):\n\tprint(value)\n\nfn finish(choice: int):\n\tmut owned = int_to_str(42) + \" original payload that needs heap storage\"\n\tif choice == 0:\n\t\towned = int_to_str(7) + \" first replacement payload that needs heap storage\"\n\t\tprint(owned)\n\telse:\n\t\tprint(owned)\n\tif choice == 2:\n\t\towned = int_to_str(8) + \" second replacement payload that needs heap storage\"\n\t\ttake(owned)\n\telse:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0)\n\tfinish(1)\n\tfinish(2)\n";
    let (diags, sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "repeated reseats must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let finish = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let cleanup = sidecar.function(finish.decl).expect("finish cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "every choice must release each live generation exactly once: {cleanup:?}"
        );
    }
    let flow = flows[tirs
        .iter()
        .position(|candidate| candidate.decl == finish.decl)
        .expect("finish Flow")]
    .clone();
    let owned_name = pool.intern_str("owned");
    let declaration = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| {
            finish.inst(value).tag == TirTag::VarDecl
                && finish.binding_name(finish.var_decl_view(value).id) == owned_name
        })
        .expect("owned declaration");
    let original = finish.var_decl_view(declaration).initializer;
    let replacements: Vec<_> = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&value| finish.inst(value).tag == TirTag::Assign)
        .map(|value| finish.assign_view(value).value)
        .collect();
    let [first, second] = replacements.as_slice() else {
        panic!("expected two replacements: {replacements:?}");
    };
    let home = flow.local_of_decl(declaration).expect("owned home");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, pool)
        .expect("repeated-reseat cleanup must resolve");
    let original_releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| {
            (cleanup.drops[release.drop].target == original
                || cleanup.drops[release.drop].target == declaration)
                && release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
        })
        .collect();
    assert_eq!(
        original_releases.len(),
        1,
        "the unchanged original path needs one release: {:?}",
        plan.releases
    );
    let original_release = original_releases[0];
    let seats = ryo_core::flow::SeatAnalysis::analyze(&flow, cleanup)
        .expect("repeated-reseat seat analysis");
    let covered = seats
        .release_generations_at(
            original_release.point,
            home,
            &cleanup.drops[original_release.drop],
        )
        .expect("covered generations");
    assert!(
        covered.contains(&ValueId::from_tir(original))
            && covered.contains(&ValueId::from_tir(*first)),
        "one current-home release must cover the original and first-replacement paths: {covered:?}"
    );
    assert!(
        !plan
            .releases
            .iter()
            .any(|release| cleanup.drops[release.drop].target == *second),
        "the second replacement must transfer to `take`: {:?}",
        plan.releases
    );
}

#[test]
fn unchanged_anchor_defers_to_later_view_use() {
    let src = "fn take(move value: str):\n\tprint(value)\n\nfn finish(choice: int):\n\tmut owned = int_to_str(42) + \" original payload that needs heap storage\"\n\tview = owned[0:2]\n\tif choice == 0:\n\t\towned = int_to_str(7) + \" replacement payload that needs heap storage\"\n\t\ttake(owned)\n\telif choice == 1:\n\t\tprint(owned)\n\t\tprint(view)\n\telse:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0)\n\tfinish(1)\n\tfinish(2)\n";
    let (diags, sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "a later view read must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let finish = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let cleanup = sidecar.function(finish.decl).expect("finish cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "the original must remain alive through the view read: {cleanup:?}"
        );
    }
    let flow = flows[tirs
        .iter()
        .position(|candidate| candidate.decl == finish.decl)
        .expect("finish Flow")]
    .clone();
    let owned_name = pool.intern_str("owned");
    let view_name = pool.intern_str("view");
    let declaration = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| {
            finish.inst(value).tag == TirTag::VarDecl
                && finish.binding_name(finish.var_decl_view(value).id) == owned_name
        })
        .expect("owned declaration");
    let original = finish.var_decl_view(declaration).initializer;
    let view_last_read = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&value| {
            matches!(
                finish.inst(value).data,
                ryo_core::tir::TirData::Var(id) if finish.binding_name(id) == view_name
            )
        })
        .last()
        .expect("view read");
    let home = flow.local_of_decl(declaration).expect("owned home");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, pool)
        .expect("view-protected cleanup must resolve");
    assert!(
        plan.releases.iter().any(|release| {
            (cleanup.drops[release.drop].target == original
                || cleanup.drops[release.drop].target == declaration)
                && release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
                && release.position
                    == DropPosition::AfterStep {
                        inst: ValueId::from_tir(view_last_read),
                    }
        }),
        "the unchanged release must follow the final view read: {:?}",
        plan.releases
    );
}

#[test]
fn unchanged_exit_without_direct_read_keeps_preterminator() {
    let src = "fn take(move value: str):\n\tprint(value)\n\nfn finish(choice: int):\n\tmut owned = int_to_str(42) + \" original payload that needs heap storage\"\n\tview = owned[0:2]\n\tif choice == 0:\n\t\towned = int_to_str(7) + \" replacement payload that needs heap storage\"\n\t\ttake(owned)\n\telse:\n\t\tprint(view)\n\nfn main():\n\tfinish(0)\n\tfinish(1)\n";
    let (diags, sidecar, tirs, mut context) = check_src_full(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "view-only control must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let finish = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let cleanup = sidecar.function(finish.decl).expect("finish cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "view-only control cleanup must be complete: {cleanup:?}"
        );
    }
    let owned_name = pool.intern_str("owned");
    let declaration = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| {
            finish.inst(value).tag == TirTag::VarDecl
                && finish.binding_name(finish.var_decl_view(value).id) == owned_name
        })
        .expect("owned declaration");
    let original = finish.var_decl_view(declaration).initializer;
    assert!(
        cleanup.drops.iter().any(|drop| {
            (drop.target == original || drop.target == declaration)
                && matches!(drop.position, DropPosition::PreTerminator { .. })
        }),
        "an unread unchanged exit must keep its edge release: {:?}",
        cleanup.drops
    );
}

#[test]
fn bypass_return_with_live_replacement_coalesces_prior_cleanup() {
    let src = "fn finish(choice: int):\n\tmut owned = int_to_str(42) + \" original payload that needs heap storage\"\n\tif choice == 0:\n\t\towned = int_to_str(7) + \" first replacement payload that needs heap storage\"\n\t\tprint(owned)\n\telse:\n\t\tprint(owned)\n\tif choice == 2:\n\t\towned = int_to_str(8) + \" second replacement payload that needs heap storage\"\n\t\tprint(owned)\n\t\treturn\n\telse:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0)\n\tfinish(1)\n\tfinish(2)\n";
    let (diags, sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "return with a live replacement must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let finish = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let cleanup = sidecar.function(finish.decl).expect("finish cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "every return path must release each live generation exactly once: {cleanup:?}"
        );
    }
    let flow = flows[tirs
        .iter()
        .position(|candidate| candidate.decl == finish.decl)
        .expect("finish Flow")]
    .clone();
    let owned_name = pool.intern_str("owned");
    let declaration = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&value| {
            finish.inst(value).tag == TirTag::VarDecl
                && finish.binding_name(finish.var_decl_view(value).id) == owned_name
        })
        .expect("owned declaration");
    let original = finish.var_decl_view(declaration).initializer;
    let replacements: Vec<_> = (1..finish.instructions.len() as u32)
        .map(TirRef::from_raw)
        .filter(|&value| finish.inst(value).tag == TirTag::Assign)
        .map(|value| finish.assign_view(value).value)
        .collect();
    let [first, second] = replacements.as_slice() else {
        panic!("expected two replacements: {replacements:?}");
    };
    let home = flow.local_of_decl(declaration).expect("owned home");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, pool)
        .expect("return cleanup must resolve");
    let original_releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| {
            (cleanup.drops[release.drop].target == original
                || cleanup.drops[release.drop].target == declaration)
                && release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
        })
        .collect();
    assert_eq!(
        original_releases.len(),
        1,
        "the unchanged original and first-replacement paths need one current-home release: {:?}",
        plan.releases
    );
    let original_release = original_releases[0];
    let seats =
        ryo_core::flow::SeatAnalysis::analyze(&flow, cleanup).expect("return seat analysis");
    let covered = seats
        .release_generations_at(
            original_release.point,
            home,
            &cleanup.drops[original_release.drop],
        )
        .expect("covered generations");
    assert!(
        covered.contains(&ValueId::from_tir(original))
            && covered.contains(&ValueId::from_tir(*first)),
        "the coalesced release must cover the original and first replacement: {covered:?}"
    );
    let second_releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| cleanup.drops[release.drop].target == *second)
        .collect();
    assert_eq!(
        second_releases.len(),
        1,
        "the live second replacement must be released once on return: {:?}",
        plan.releases
    );
}

#[test]
fn unchanged_reseat_with_conditional_read_false_covers_cleanup() {
    let src = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn take(move value: str):\n\tprint(value)\n\nfn finish(choice: int, read: bool):\n\tmut owned = make(0)\n\tif choice == 0:\n\t\towned = make(1)\n\t\tprint(owned)\n\telse:\n\t\tprint(owned)\n\tif read:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0, false)\n\tfinish(0, true)\n\tfinish(1, false)\n\tfinish(1, true)\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "all conditional-read outcomes must be valid: {diags:?}"
    );
    let pool = context.pool();
    let tir = tirs
        .iter()
        .find(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let flow = &flows[tirs
        .iter()
        .position(|candidate| candidate.decl == tir.decl)
        .expect("finish Flow")];
    let cleanup = sidecar.function(tir.decl).expect("finish cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "the skipped read must not suppress cleanup: {cleanup:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("conditional-read cleanup plan");
    let owned_name = pool.find_str("owned").expect("owned name");
    let declaration = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| {
            tir.inst(r).tag == TirTag::VarDecl
                && tir.binding_name(tir.var_decl_view(r).id) == owned_name
        })
        .expect("owned declaration");
    let home = flow.local_of_decl(declaration).expect("owned home");
    assert!(
        plan.releases.iter().any(|release| {
            release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
        }),
        "the unchanged original must have a release even when the conditional read is skipped: {:?}",
        plan.releases
    );
}

#[test]
fn moved_alias_and_replacement_keep_distinct_cleanup_homes() {
    let src = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn main():\n\tmut a = make(0)\n\tb = a\n\ta = make(1)\n\tprint(b)\n\tprint(a)\n";
    let (diags, sidecar, tirs, flows, mut context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "the moved alias and replacement must be valid: {diags:?}"
    );
    let pool = context.pool_mut();
    let tir = &tirs[1];
    let flow = &flows[1];
    let mut declaration = |name| {
        let name = pool.intern_str(name);
        (1..tir.instructions.len() as u32)
            .map(TirRef::from_raw)
            .find(|&r| {
                tir.inst(r).tag == TirTag::VarDecl
                    && tir.binding_name(tir.var_decl_view(r).id) == name
            })
            .expect("local declaration")
    };
    let a_declaration = declaration("a");
    let b_declaration = declaration("b");
    let a_home = flow
        .local_of_decl(ValueId::from_tir(a_declaration))
        .expect("a home");
    let b_home = flow
        .local_of_decl(ValueId::from_tir(b_declaration))
        .expect("b home");
    let cleanup = sidecar.function(tir.decl).expect("main cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "both allocations need exactly-once cleanup: {cleanup:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("alias cleanup plan");
    for (home, name) in [(a_home, "a"), (b_home, "b")] {
        let releases: Vec<_> = plan
            .releases
            .iter()
            .filter(|release| {
                release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
            })
            .collect();
        assert_eq!(
            releases.len(),
            1,
            "{name} must release its own allocation exactly once: {:?}",
            plan.releases
        );
    }
}

#[test]
fn short_circuit_conditional_move_plans_only_live_edges() {
    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let str_ty = pool.str_();
    let void = pool.void();
    let span = ryo_core::span::Span::EMPTY;
    let choice = ryo_core::tir::TirParam::new(
        ryo_core::tir::BindingId::from_index(0),
        pool.intern_str("choice"),
        bool_ty,
        ryo_core::tir::ParamMode::Borrow,
        span,
    );
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![choice], void, span);
    let owned = test_declare(&mut builder, pool.intern_str("owned"), str_ty, true);
    let left = builder.str_const(pool.intern_str("original heap payload"), str_ty, span);
    let right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let producer = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
    let declaration = builder.var_decl(owned, true, str_ty, producer, span);
    let read = builder.var(owned, str_ty, span);
    let consume = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("consume_bool"),
        &[read],
        &[ryo_core::tir::ParamMode::Move],
        bool_ty,
        span,
    );
    let choice_read = builder.var(ryo_core::tir::BindingId::from_index(0), bool_ty, span);
    let condition = builder.binary(TirTag::BoolAnd, bool_ty, choice_read, consume, span);
    let then_value = builder.str_const(pool.intern_str("then"), str_ty, span);
    let then_print = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[then_value],
        &all_borrow(&[then_value]),
        void,
        span,
    );
    let if_stmt = builder.if_stmt(condition, &[then_print], &[], None, void, span);
    let done = builder.str_const(pool.intern_str("done"), str_ty, span);
    let done_print = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[done],
        &all_borrow(&[done]),
        void,
        span,
    );
    let tir = builder.finish(&[declaration, if_stmt, done_print]);
    let flow = build_flow(&tir, &pool);
    flow.require_available(&pool)
        .expect("short-circuit transfer Flow must be available");
    let home = flow.local_of_decl(declaration).expect("owned home");
    let source = flow.temp_of(producer).expect("producer place");
    let mut cleanup = FunctionSidecar::for_analysis(&flow, &pool).expect("analysis cleanup");
    cleanup
        .transfers
        .push(ryo_core::ownership::StorageTransfer {
            source,
            target: producer.into(),
            site: consume.into(),
        });
    cleanup.drops.push(ryo_core::flow::DropOp {
        position: ryo_core::flow::DropPosition::BlockStart {
            block: ryo_core::flow::BlockId(2),
        },
        target: declaration.into(),
        binding: Some(home),
        span,
    });
    cleanup.seal();
    let transfer_block = flow.step_block_of(consume).expect("transfer block");
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, &cleanup, &pool)
        .expect("short-circuit cleanup must resolve");
    let home_releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home))
        .collect();
    assert_eq!(
        home_releases.len(),
        1,
        "only the retaining path needs a current-home release: {:?}",
        plan.releases
    );
    assert_eq!(
        home_releases[0].position,
        ryo_core::flow::DropPosition::AfterEdge {
            from: ryo_core::flow::BlockId(0),
            to: ryo_core::flow::BlockId(2),
        },
        "the release must stay on the retaining LHS-false edge"
    );
    assert_ne!(home_releases[0].point.block, transfer_block);
}

#[test]
fn unchanged_reseat_with_two_conditional_reads_covers_every_path() {
    let src = "fn make(tag: int) -> str:\n\treturn int_to_str(tag) + \" heap payload that needs cleanup\"\n\nfn finish(choice: int, first: bool, second: bool):\n\tmut owned = make(0)\n\tif choice == 0:\n\t\towned = make(1)\n\t\tprint(owned)\n\telse:\n\t\tprint(owned)\n\tif first:\n\t\tprint(owned)\n\tif second:\n\t\tprint(owned)\n\nfn main():\n\tfinish(0, false, false)\n\tfinish(0, false, true)\n\tfinish(0, true, false)\n\tfinish(0, true, true)\n\tfinish(1, false, false)\n\tfinish(1, false, true)\n\tfinish(1, true, false)\n\tfinish(1, true, true)\n";
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "all independent conditional-read outcomes must be valid: {diags:?}"
    );
    let pool = context.pool();
    let index = tirs
        .iter()
        .position(|tir| pool.str(tir.name) == "finish")
        .expect("finish body");
    let cleanup = sidecar.function(tirs[index].decl).expect("finish cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "each non-transferring path must release the unchanged generation exactly once: {cleanup:?}"
        );
    }
    let flow = &flows[index];
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("two-conditional-read cleanup plan");
    let owned = pool.find_str("owned").expect("owned name");
    let declaration = (1..tirs[index].instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| {
            tirs[index].inst(r).tag == TirTag::VarDecl
                && tirs[index].binding_name(tirs[index].var_decl_view(r).id) == owned
        })
        .expect("owned declaration");
    let home = flow.local_of_decl(declaration).expect("owned home");
    assert!(
        plan.releases.iter().any(
            |release| release.storage == ryo_core::flow::cleanup::ReleaseStorage::Binding(home)
        ),
        "the unchanged generation must retain executable cleanup: {:?}",
        plan.releases
    );
}

fn saved_read_replacement_fixture(
    parameter_backed: bool,
) -> (
    Flow,
    Tir,
    InternPool,
    Vec<ValueId>,
    FunctionSidecar,
    Vec<Diag>,
) {
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let void = pool.void();
    let span = ryo_core::span::Span::EMPTY;
    let params = if parameter_backed {
        vec![
            TirParam::new(
                ryo_core::tir::BindingId::from_index(0),
                pool.intern_str("p"),
                str_ty,
                ParamMode::Move,
                span,
            ),
            TirParam::new(
                ryo_core::tir::BindingId::from_index(1),
                pool.intern_str("q"),
                str_ty,
                ParamMode::Move,
                span,
            ),
        ]
    } else {
        Vec::new()
    };
    let mut builder = TirBuilder::new(main, params, void, span);
    let s = test_declare(&mut builder, pool.intern_str("s"), str_ty, true);
    let saved = test_declare(&mut builder, pool.intern_str("saved"), str_ty, false);
    let concat = |builder: &mut TirBuilder, text: &str, pool: &mut InternPool| {
        let left = builder.str_const(pool.intern_str(text), str_ty, span);
        let right = builder.str_const(pool.intern_str(" heap storage"), str_ty, span);
        builder.binary(TirTag::StrConcat, str_ty, left, right, span)
    };
    let (original, intermediate, final_value, direct_declaration, direct_assignment) =
        if parameter_backed {
            let original = builder.var(ryo_core::tir::BindingId::from_index(0), str_ty, span);
            let final_value = builder.var(ryo_core::tir::BindingId::from_index(1), str_ty, span);
            let direct_declaration = builder.var_decl(s, true, str_ty, TirRef::param(0), span);
            let direct_assignment = builder.assign(s, str_ty, TirRef::param(1), span);
            (
                original,
                None,
                final_value,
                Some(direct_declaration),
                Some(direct_assignment),
            )
        } else {
            let original = concat(&mut builder, "original", &mut pool);
            let final_value = concat(&mut builder, "final", &mut pool);
            (
                original,
                Some(concat(&mut builder, "intermediate", &mut pool)),
                final_value,
                None,
                None,
            )
        };
    let declaration = builder.var_decl(s, true, str_ty, original, span);
    let saved_read = builder.var(s, str_ty, span);
    let saved_statement = builder.unary(TirTag::ExprStmt, void, saved_read, span);
    let mut roots = vec![declaration, saved_statement];
    if let Some(intermediate) = intermediate {
        roots.push(builder.assign(s, str_ty, intermediate, span));
    }
    let final_assignment = builder.assign(s, str_ty, final_value, span);
    roots.push(final_assignment);
    let current_read = builder.var(s, str_ty, span);
    let saved_declaration = builder.var_decl(saved, false, str_ty, current_read, span);
    let replacement_declaration = builder.var_decl(saved, false, str_ty, saved_read, span);
    roots.push(saved_declaration);
    let final_read = builder.var(s, str_ty, span);
    roots.push(builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[final_read],
        &all_borrow(&[final_read]),
        void,
        span,
    ));
    let saved_result = builder.var(saved, str_ty, span);
    roots.push(builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[saved_result],
        &all_borrow(&[saved_result]),
        void,
        span,
    ));
    let tir = builder.finish(&roots);
    let flow = build_flow(&tir, &pool);
    let mut transform = flow.transform();
    if let (Some(direct_declaration), Some(direct_assignment)) =
        (direct_declaration, direct_assignment)
    {
        transform = transform
            .replace_value(
                ValueId::from_tir(declaration),
                flow.values()
                    .inst(ValueId::from_tir(direct_declaration))
                    .data,
            )
            .replace_value(
                ValueId::from_tir(final_assignment),
                flow.values()
                    .inst(ValueId::from_tir(direct_assignment))
                    .data,
            );
    }
    let flow = transform
        .replace_value(
            ValueId::from_tir(saved_declaration),
            flow.values()
                .inst(ValueId::from_tir(replacement_declaration))
                .data,
        )
        .finish(&pool)
        .expect("saved read across replacements must publish");
    flow.require_available(&pool)
        .expect("saved read across replacements must remain available");
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    let cleanup = take_function_sidecar(&mut sidecar, tir.decl);
    let generations = if parameter_backed {
        vec![
            ValueId::from_tir(declaration),
            ValueId::from_tir(final_assignment),
        ]
    } else {
        std::iter::once(original)
            .chain(intermediate)
            .chain(std::iter::once(final_value))
            .map(ValueId::from_tir)
            .collect()
    };
    (flow, tir, pool, generations, cleanup, sink.into_diags())
}

fn assert_allocation_released_once(
    flow: &Flow,
    cleanup: &FunctionSidecar,
    pool: &InternPool,
    target: ValueId,
) {
    use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};
    use std::collections::BTreeSet;

    let analysis = ryo_core::flow::SeatAnalysis::analyze(flow, cleanup).expect("seat analysis");
    let plan = CleanupPlan::resolve(flow, cleanup, pool).expect("cleanup plan");
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| match release.storage {
            ReleaseStorage::Value(value) => value == target,
            ReleaseStorage::Binding(home) => analysis
                .current_generations_at(release.point, home)
                .is_ok_and(|generations| generations.contains(&target)),
        })
        .collect();
    let resolved: Vec<_> = plan
        .releases
        .iter()
        .map(|release| {
            let generations = match release.storage {
                ReleaseStorage::Value(value) => BTreeSet::from([value]),
                ReleaseStorage::Binding(home) => analysis
                    .current_generations_at(release.point, home)
                    .unwrap_or_default(),
            };
            (release, generations)
        })
        .collect();
    let displacements = cleanup
        .free_on_reassign
        .iter()
        .flatten()
        .filter(|&&candidate| candidate == target)
        .count();
    assert_eq!(
        releases.len() + displacements,
        1,
        "{target:?} must be released exactly once: {resolved:?}; displacements={displacements}"
    );
}

#[test]
fn saved_read_across_two_replacements_releases_intermediate_allocation() {
    let (flow, _tir, pool, generations, cleanup, diags) = saved_read_replacement_fixture(false);
    assert!(
        !diags
            .iter()
            .any(|diag| diag.severity == ryo_core::diag::Severity::Error),
        "all three generations must remain valid: {diags:?}"
    );
    assert_eq!(generations.len(), 3, "fixture needs three allocations");
    for generation in generations {
        assert_allocation_released_once(&flow, &cleanup, &pool, generation);
    }
}

#[test]
fn parameter_backed_saved_read_does_not_move_replacement_allocation() {
    let (flow, _tir, pool, generations, cleanup, diags) = saved_read_replacement_fixture(true);
    assert!(
        !diags
            .iter()
            .any(|diag| diag.severity == ryo_core::diag::Severity::Error),
        "moving the saved original must leave the replacement readable: {diags:?}"
    );
    assert_eq!(generations.len(), 2, "fixture needs both parameters");
    for generation in generations {
        assert_allocation_released_once(&flow, &cleanup, &pool, generation);
    }
}

fn parameter_saved_read_series(
    replacements: usize,
    borrow_saved: bool,
) -> (
    Flow,
    Tir,
    InternPool,
    Vec<ValueId>,
    FunctionSidecar,
    Vec<Diag>,
) {
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let void = pool.void();
    let span = ryo_core::span::Span::EMPTY;
    let params: Vec<_> = (0..=replacements)
        .map(|index| {
            TirParam::new(
                ryo_core::tir::BindingId::from_index(index),
                pool.intern_str(&format!("p{index}")),
                str_ty,
                ParamMode::Move,
                span,
            )
        })
        .collect();
    let mut builder = TirBuilder::new(main, params, void, span);
    let s = test_declare(&mut builder, pool.intern_str("s"), str_ty, true);
    let saved = test_declare(&mut builder, pool.intern_str("saved"), str_ty, false);
    let original = builder.var(ryo_core::tir::BindingId::from_index(0), str_ty, span);
    let direct_declaration = builder.var_decl(s, true, str_ty, TirRef::param(0), span);
    let declaration = builder.var_decl(s, true, str_ty, original, span);
    let saved_read = builder.var(s, str_ty, span);
    let saved_statement = builder.unary(TirTag::ExprStmt, void, saved_read, span);
    let mut roots = vec![declaration, saved_statement];
    let mut direct_assignments = Vec::new();
    let mut generations = vec![ValueId::from_tir(declaration)];
    for index in 1..=replacements {
        let value = builder.var(ryo_core::tir::BindingId::from_index(index), str_ty, span);
        let assignment = builder.assign(s, str_ty, value, span);
        let direct = builder.assign(s, str_ty, TirRef::param(index), span);
        generations.push(ValueId::from_tir(assignment));
        direct_assignments.push((assignment, direct));
        roots.push(assignment);
    }
    let (saved_site, replacement_site) = if borrow_saved {
        let current_read = builder.var(s, str_ty, span);
        let call = builder.call(
            ryo_core::declaration::DeclId::NONE,
            pool.intern_str("print"),
            &[current_read],
            &[ParamMode::Borrow],
            void,
            span,
        );
        let replacement = builder.call(
            ryo_core::declaration::DeclId::NONE,
            pool.intern_str("print"),
            &[saved_read],
            &[ParamMode::Borrow],
            void,
            span,
        );
        roots.push(call);
        (call, replacement)
    } else {
        let current_read = builder.var(s, str_ty, span);
        let saved_declaration = builder.var_decl(saved, false, str_ty, current_read, span);
        let replacement = builder.var_decl(saved, false, str_ty, saved_read, span);
        roots.push(saved_declaration);
        (saved_declaration, replacement)
    };
    let final_read = builder.var(s, str_ty, span);
    roots.push(builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[final_read],
        &all_borrow(&[final_read]),
        void,
        span,
    ));
    if !borrow_saved {
        let saved_result = builder.var(saved, str_ty, span);
        roots.push(builder.call(
            ryo_core::declaration::DeclId::NONE,
            pool.intern_str("print"),
            &[saved_result],
            &all_borrow(&[saved_result]),
            void,
            span,
        ));
    }
    let tir = builder.finish(&roots);
    let flow = build_flow(&tir, &pool);
    let mut transform = flow.transform().replace_value(
        ValueId::from_tir(declaration),
        flow.values()
            .inst(ValueId::from_tir(direct_declaration))
            .data,
    );
    for (assignment, direct) in direct_assignments {
        transform = transform.replace_value(
            ValueId::from_tir(assignment),
            flow.values().inst(ValueId::from_tir(direct)).data,
        );
    }
    let flow = transform
        .replace_value(
            ValueId::from_tir(saved_site),
            flow.values().inst(ValueId::from_tir(replacement_site)).data,
        )
        .finish(&pool)
        .expect("successive parameter saved reads must publish");
    flow.require_available(&pool)
        .expect("successive parameter saved reads must remain available");
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    let cleanup = take_function_sidecar(&mut sidecar, tir.decl);
    (flow, tir, pool, generations, cleanup, sink.into_diags())
}

#[test]
fn parameter_saved_read_successive_replacements_release_every_generation() {
    let (flow, _tir, pool, generations, cleanup, diags) = parameter_saved_read_series(2, false);
    assert!(
        !diags
            .iter()
            .any(|diag| diag.severity == ryo_core::diag::Severity::Error),
        "the final saved-p and current-generation reads must be valid: {diags:?}"
    );
    assert_eq!(generations.len(), 3, "fixture needs p, q, and r");
    for generation in generations {
        assert_allocation_released_once(&flow, &cleanup, &pool, generation);
    }
}

#[test]
fn borrowed_saved_read_releases_every_generation() {
    let (flow, _tir, pool, generations, cleanup, diags) = parameter_saved_read_series(1, true);
    assert!(
        !diags
            .iter()
            .any(|diag| diag.severity == ryo_core::diag::Severity::Error),
        "the borrowed saved-p and current-generation reads must be valid: {diags:?}"
    );
    assert_eq!(
        generations.len(),
        2,
        "fixture needs saved-p and replacement-q"
    );
    for generation in generations {
        assert_allocation_released_once(&flow, &cleanup, &pool, generation);
    }
}

#[test]
fn returning_arm_write_is_not_captured_by_join_read() {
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
            pool.intern_str("s"),
            str_ty,
            ParamMode::Inout,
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
    let mut builder = TirBuilder::new(main, params, str_ty, span);
    let s = ryo_core::tir::BindingId::from_index(1);
    let q_value = builder.var(ryo_core::tir::BindingId::from_index(2), str_ty, span);
    let q_assignment = builder.assign(s, str_ty, q_value, span);
    let direct_q_assignment = builder.assign(s, str_ty, TirRef::param(2), span);
    let early_value = builder.str_const(pool.intern_str("early"), str_ty, span);
    let early_return = builder.unary(TirTag::Return, str_ty, early_value, span);
    let condition = builder.var(ryo_core::tir::BindingId::from_index(0), bool_ty, span);
    let branch = builder.if_stmt(
        condition,
        &[q_assignment, early_return],
        &[],
        None,
        void,
        span,
    );
    let join_read = builder.var(s, str_ty, span);
    let join_statement = builder.unary(TirTag::ExprStmt, void, join_read, span);
    let r_left = builder.str_const(pool.intern_str("r"), str_ty, span);
    let r_right = builder.str_const(pool.intern_str(" heap storage"), str_ty, span);
    let r_value = builder.binary(TirTag::StrConcat, str_ty, r_left, r_right, span);
    let r_assignment = builder.assign(s, str_ty, r_value, span);
    let current_read = builder.var(s, str_ty, span);
    let join_use = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[current_read],
        &all_borrow(&[current_read]),
        void,
        span,
    );
    let replacement_use = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[join_read],
        &all_borrow(&[join_read]),
        void,
        span,
    );
    let final_read = builder.var(s, str_ty, span);
    let final_use = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[final_read],
        &all_borrow(&[final_read]),
        void,
        span,
    );
    let tir = builder.finish(&[branch, join_statement, r_assignment, join_use, final_use]);
    let flow = build_flow(&tir, &pool);
    let flow = flow
        .transform()
        .replace_value(
            ValueId::from_tir(q_assignment),
            flow.values()
                .inst(ValueId::from_tir(direct_q_assignment))
                .data,
        )
        .replace_value(
            ValueId::from_tir(join_use),
            flow.values().inst(ValueId::from_tir(replacement_use)).data,
        )
        .finish(&pool)
        .expect("returning-arm replacement must publish");
    flow.require_available(&pool)
        .expect("returning-arm replacement must remain available");
    let mut sink = DiagSink::new();
    let _sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(
        !sink.has_errors(),
        "the joined and final reads must be valid: {:?}",
        sink.into_diags()
    );
    #[cfg(debug_assertions)]
    {
        let own = super::super::cleanup_validation::take_test_ownership(tir.name)
            .expect("captured ownership");
        assert_eq!(
            own.generations_at_read(join_read.into()).cloned(),
            Some(GenerationSet::from([ValueId::param(1)])),
            "the fallthrough read must capture the original parameter, not the returning arm's write"
        );
    }
}

#[test]
fn conditional_saved_read_move_releases_retaining_arm() {
    use ryo_core::flow::DropPosition;
    use ryo_core::flow::cleanup::{CleanupPlan, ReleaseStorage};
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
    let s = test_declare(&mut builder, pool.intern_str("s"), str_ty, true);
    let saved = test_declare(&mut builder, pool.intern_str("saved"), str_ty, false);
    let original = builder.var(ryo_core::tir::BindingId::from_index(1), str_ty, span);
    let direct_declaration = builder.var_decl(s, true, str_ty, TirRef::param(1), span);
    let declaration = builder.var_decl(s, true, str_ty, original, span);
    let saved_read = builder.var(s, str_ty, span);
    let saved_statement = builder.unary(TirTag::ExprStmt, void, saved_read, span);
    let q_value = builder.var(ryo_core::tir::BindingId::from_index(2), str_ty, span);
    let q_assignment = builder.assign(s, str_ty, q_value, span);
    let direct_q_assignment = builder.assign(s, str_ty, TirRef::param(2), span);
    let current_read = builder.var(s, str_ty, span);
    let saved_declaration = builder.var_decl(saved, false, str_ty, current_read, span);
    let replacement_declaration = builder.var_decl(saved, false, str_ty, saved_read, span);
    let saved_result = builder.var(saved, str_ty, span);
    let saved_use = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[saved_result],
        &all_borrow(&[saved_result]),
        void,
        span,
    );
    let condition = builder.var(ryo_core::tir::BindingId::from_index(0), bool_ty, span);
    let branch = builder.if_stmt(
        condition,
        &[saved_declaration, saved_use],
        &[],
        None,
        void,
        span,
    );
    let final_read = builder.var(s, str_ty, span);
    let final_use = builder.call(
        ryo_core::declaration::DeclId::NONE,
        pool.intern_str("print"),
        &[final_read],
        &all_borrow(&[final_read]),
        void,
        span,
    );
    let tir = builder.finish(&[
        declaration,
        saved_statement,
        q_assignment,
        branch,
        final_use,
    ]);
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
            ValueId::from_tir(saved_declaration),
            flow.values()
                .inst(ValueId::from_tir(replacement_declaration))
                .data,
        )
        .finish(&pool)
        .expect("conditional saved-read move must publish");
    flow.require_available(&pool)
        .expect("conditional saved-read move must remain available");
    let mut sink = DiagSink::new();
    let mut sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(
        !sink.has_errors(),
        "both conditional saved-read outcomes must be valid: {:?}",
        sink.into_diags()
    );
    let cleanup = take_function_sidecar(&mut sidecar, tir.decl);
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "both arms must have complete saved-generation cleanup: {cleanup:?}"
        );
    }
    let plan = CleanupPlan::resolve(&flow, &cleanup, &pool).expect("conditional cleanup plan");
    let original = ValueId::from_tir(declaration);
    let replacement = ValueId::from_tir(q_assignment);
    let else_block = flow.branch_arm_blocks(branch).else_block;
    assert!(
        plan.releases.iter().any(|release| {
            release.storage == ReleaseStorage::Value(original)
                && release.position == DropPosition::PreTerminator { block: else_block }
        }),
        "the retaining arm must release saved-p as an exact generation: {:?}; schedule={:?}",
        plan.releases,
        cleanup.drops
    );
    let saved_home = flow.local_of_decl(saved_declaration).expect("saved home");
    let analysis = ryo_core::flow::SeatAnalysis::analyze(&flow, &cleanup).expect("seat analysis");
    assert!(
        plan.releases.iter().any(|release| {
            release.storage == ReleaseStorage::Binding(saved_home)
                && analysis
                    .current_generations_at(release.point, saved_home)
                    .is_ok_and(|generations| generations.contains(&original))
        }),
        "the moving arm must retain destination cleanup for saved-p: {:?}",
        plan.releases
    );
    let s_home = flow.local_of_decl(declaration).expect("s home");
    assert!(
        plan.releases.iter().any(|release| {
            release.storage == ReleaseStorage::Binding(s_home)
                && analysis
                    .current_generations_at(release.point, s_home)
                    .is_ok_and(|generations| generations.contains(&replacement))
        }),
        "the current q generation must remain valid and released after the join: {:?}",
        plan.releases
    );
}
