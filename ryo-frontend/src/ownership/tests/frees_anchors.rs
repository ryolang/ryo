use super::super::*;
use super::common::*;
use ryo_core::declaration::DeclId;
use ryo_core::flow::DropPosition;

#[test]
fn conditional_dead_reassign_schedules_fallthrough_drop() {
    // `mut s = "a"; if c: s = "b"` with s never read after.
    // The taken arm drops "a" (free_on_reassign) and the drain frees
    // "b"; the fall-through edge must also release "a".
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let lit_b = tb.str_const(pool.intern_str("b"), str_ty, span);
    let asg = test_assign(&mut tb, s, str_ty, lit_b, span);
    let if_s = tb.if_stmt(cond, &[asg], &[], None, void, span);
    let tir = tb.finish(&[decl, if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    let drops: Vec<_> = sc.drops.iter().filter(|d| d.target == lit_a).collect();
    assert_eq!(
        drops.len(),
        1,
        "expected one exit drop for the pre-branch owner; got {:?}",
        sc.drops
    );
    let flow = build_flow(&tir, &pool);
    assert_eq!(
        drops[0].position,
        DropPosition::PreTerminator {
            block: flow.branch_arm_blocks(if_s).else_block,
        },
    );
}

#[test]
fn conditional_reassign_all_arms_reseated_no_drop() {
    // `if c: s = "b" else: s = "d"` — every arm reseats, so the
    // pre-branch buffer is dropped by free_on_reassign on every
    // path; no ConditionalDeadDrop may be scheduled.
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let lit_b = tb.str_const(pool.intern_str("b"), str_ty, span);
    let asg_then = test_assign(&mut tb, s, str_ty, lit_b, span);
    let lit_d = tb.str_const(pool.intern_str("d"), str_ty, span);
    let asg_else = test_assign(&mut tb, s, str_ty, lit_d, span);
    let if_s = tb.if_stmt(cond, &[asg_then], &[], Some(&[asg_else]), void, span);
    let tir = tb.finish(&[decl, if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops.iter().all(|d| d.target != lit_a),
        "each arm releases the original owner when it reassigns the binding: {:?}",
        sc.drops
    );
}

#[test]
fn loop_dead_reassign_anchors_after_loop() {
    // `mut s = "a"; while c: s = "b"` with s never read
    // after. The dead-store Free must anchor AFTER THE LOOP (not
    // after the in-loop assign): the in-loop anchor never fires on
    // the zero-iteration path, leaking the pre-loop buffer. The
    // after-loop anchor emits the binding's current FatLocals —
    // final value on taken paths, pre-loop value on zero iterations.
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let lit_b = tb.str_const(pool.intern_str("b"), str_ty, span);
    let asg = test_assign(&mut tb, s, str_ty, lit_b, span);
    let wl = tb.while_loop(cond, &[asg], void, span);
    let tir = tb.finish(&[decl, wl]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == wl && fp.target == lit_b),
        "expected a Free anchored after the loop for the binding's value; schedule = {:?}",
        sc.drops
    );
    assert!(
        !sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == asg && fp.target == lit_b),
        "the in-loop dead-store Free must move to the loop anchor (it never fires on zero iterations); schedule = {:?}",
        sc.drops
    );
}

#[test]
fn loop_dead_reassign_with_return_keeps_in_body_free() {
    // When the loop body can `return`, the after-loop anchor
    // is unreachable on the return path — the in-body Free must stay
    // alongside the after-loop one.
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let lit_b = tb.str_const(pool.intern_str("b"), str_ty, span);
    let asg = test_assign(&mut tb, s, str_ty, lit_b, span);
    let ret = tb.return_void(void, span);
    let wl = tb.while_loop(cond, &[asg, ret], void, span);
    let tir = tb.finish(&[decl, wl]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == wl && fp.target == lit_b),
        "expected the after-loop Free; schedule = {:?}",
        sc.drops
    );
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == asg && fp.target == lit_b),
        "a returning body keeps the in-body Free (return path); schedule = {:?}",
        sc.drops
    );
}

#[test]
fn loop_local_dead_value_keeps_in_body_anchor() {
    // Guard: a value DECLARED inside the loop body is not a
    // pre-loop binding — its Free must stay anchored in the body
    // (the binding's FatLocals don't exist on the zero-iteration
    // path).
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let t = pool.intern_str("t");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let lit_x = tb.str_const(pool.intern_str("x"), str_ty, span);
    let decl = test_var_decl(&mut tb, t, false, str_ty, lit_x, span);
    let wl = tb.while_loop(cond, &[decl], void, span);
    let tir = tb.finish(&[wl]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == decl && fp.target == lit_x),
        "loop-local dead value keeps its in-body Free; schedule = {:?}",
        sc.drops
    );
    assert!(
        !sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == wl),
        "loop-local value must NOT be re-anchored after the loop; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn last_use_inside_loop_anchors_after_loop() {
    // Conditional last use: `mut s = "a";
    // for i in range(0, 3): print(s)`. The last read of `s` is
    // inside the loop body, but freeing there is a UAF — the next
    // iteration reads the freed buffer. The value is dead on ALL
    // paths only at the loop exit, so the Free must anchor after
    // the loop statement.
    use ryo_core::span::Span;
    use ryo_core::tir::{ParamMode, TirBuilder};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let int_ty = pool.int();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let i = pool.intern_str("i");
    let print = pool.intern_str("print");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let zero = tb.int_const(0, int_ty, span);
    let three = tb.int_const(3, int_ty, span);
    let induction = test_declare(&mut tb, i, int_ty, false);
    let sv = test_var(&mut tb, s, str_ty, span);
    let pr = tb.call(DeclId::NONE, print, &[sv], &[ParamMode::Borrow], void, span);
    let fr = test_for_range(&mut tb, induction, zero, three, &[pr], void, span);
    let tir = tb.finish(&[decl, fr]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == fr && fp.target == lit_a),
        "the last-use Free must anchor after the loop (in-body anchoring frees s between iterations — UAF); schedule = {:?}",
        sc.drops
    );
    assert!(
        !sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == sv && fp.target == lit_a),
        "no Free may anchor after the in-loop read itself; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn last_use_inside_if_anchors_after_if() {
    // Same family through an if: `mut s = "a"; if d: print(s)` —
    // anchoring after the in-arm read leaks `s` on the not-taken
    // path; the merge point is where the value is dead on all paths.
    use ryo_core::span::Span;
    use ryo_core::tir::{ParamMode, TirBuilder};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let print = pool.intern_str("print");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let sv = test_var(&mut tb, s, str_ty, span);
    let pr = tb.call(DeclId::NONE, print, &[sv], &[ParamMode::Borrow], void, span);
    let if_s = tb.if_stmt(cond, &[pr], &[], None, void, span);
    let tir = tb.finish(&[decl, if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == if_s && fp.target == lit_a),
        "the last-use Free must anchor after the if (in-arm anchoring leaks on the not-taken path); schedule = {:?}",
        sc.drops
    );
}

#[test]
fn return_epilogue_frees_live_local() {
    // Return-epilogue: `mut s = "a"; if d: print(s) else: return`.
    // On the else path, `s` is still live at the return and nothing
    // freed it — the last-use Free anchors in the sibling then-arm,
    // which the else path never reaches. An early return must
    // destroy the function's still-owned locals on ITS path.
    use ryo_core::span::Span;
    use ryo_core::tir::{ParamMode, TirBuilder};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let print = pool.intern_str("print");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let sv = test_var(&mut tb, s, str_ty, span);
    let pr = tb.call(DeclId::NONE, print, &[sv], &[ParamMode::Borrow], void, span);
    let ret = tb.return_void(void, span);
    let if_s = tb.if_stmt(cond, &[pr], &[], Some(&[ret]), void, span);
    let tir = tb.finish(&[decl, if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == ret && fp.target == lit_a),
        "the still-live local must be freed on the early-return path; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn return_epilogue_skips_consumed_return_value() {
    // `fn f() -> str: s = "a"; return s` — the returned value moved
    // out; an epilogue Free for it would be a use-after-free in the
    // caller.
    use ryo_core::span::Span;
    use ryo_core::tir::{TirBuilder, TirData, TirTag};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let f = pool.intern_str("f");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(f, vec![], str_ty, span);
    let lit = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit, span);
    let sv = test_var(&mut tb, s, str_ty, span);
    let ret = tb.push_typed(TirTag::Return, TirData::UnOp(sv), str_ty, span);
    let tir = tb.finish(&[decl, ret]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        !sc.drops
            .iter()
            .any(|fp| fp.target == lit && fp.position.anchor_inst().unwrap() == ret),
        "the returned value moved out — no epilogue Free for it; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn return_epilogue_skips_dead_store_owned() {
    // `mut s = "a"; if d: return` with s never read: the dead-store
    // drain already frees `s` right after its declaration (covering
    // every path), so no epilogue Free may be added for it.
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let ret = tb.return_void(void, span);
    let if_s = tb.if_stmt(cond, &[ret], &[], None, void, span);
    let tir = tb.finish(&[decl, if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        !sc.drops
            .iter()
            .any(|fp| fp.target == lit_a && fp.position.anchor_inst().unwrap() == ret),
        "dead-store-owned value is already freed at its decl — no epilogue Free; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn return_epilogue_covers_move_param() {
    // `fn f(move s: str): if d: return` — the owned param is still
    // Valid at the early return; the callee must destroy it there
    // (the never-read param's Free anchors after the last body
    // stmt, which the early-return path never reaches).
    use ryo_core::span::Span;
    use ryo_core::tir::{ParamMode, TirBuilder, TirParam};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let f = pool.intern_str("f");
    let s = pool.intern_str("s");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(
        f,
        vec![TirParam {
            id: ryo_core::tir::BindingId::from_index(0),
            name: s,
            ty: str_ty,
            mode: ParamMode::Move,
            span,
        }],
        void,
        span,
    );
    let cond = tb.bool_const(true, bool_ty, span);
    let ret = tb.return_void(void, span);
    let if_s = tb.if_stmt(cond, &[ret], &[], None, void, span);
    let tir = tb.finish(&[if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == ret && fp.target == TirRef::param(0)),
        "an owned param must be destroyed on the early-return path; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn return_epilogue_ignores_loop_local_declared_after_return() {
    // An early return lexically BEFORE a loop-local's declaration must
    // not receive an epilogue Free for that local: loop fixed-point
    // seeding leaves the owner `Valid` at the return even though its
    // producer is unreachable from it, and the epilogue covered-dedup
    // cannot see the real last-use Free (anchored later, inside the
    // loop body). Scheduling that Free made codegen abort with "no
    // ValueRepr cached" (a loop-local declared after an early-returning
    // guard).
    let src = "fn adv(inout p: int):\n\tp += 1\n\nfn f(s: str) -> str:\n\tmut p = 0\n\twhile true:\n\t\tif p >= 10:\n\t\t\treturn \"<none>\"\n\t\tk = str(s[0:2])\n\t\tadv(&p)\n\t\tif k == s:\n\t\t\treturn k\n\treturn \"<none>\"\n";
    let (diags, sidecar, tirs, _pool) = check_src_full(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.severity == ryo_core::diag::Severity::Error),
        "no errors expected; got: {diags:?}"
    );
    let f_idx = tirs
        .iter()
        .position(|t| {
            t.body_stmts()
                .iter()
                .any(|s| t.inst(s).tag == ryo_core::tir::TirTag::WhileLoop)
        })
        .expect("function with a while loop");
    let tir = &tirs[f_idx];
    let loop_stmt = tir
        .body_stmts()
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::WhileLoop)
        .expect("while loop stmt");
    let loop_body = tir.while_loop_view(loop_stmt).body;
    // The bounds-guard if's then-arm holds the early return.
    let early_return = loop_body
        .iter()
        .find_map(|s| {
            if tir.inst(s).tag != ryo_core::tir::TirTag::IfStmt {
                return None;
            }
            let v = tir.if_stmt_view(s);
            v.then_stmts
                .get(0)
                .filter(|&r| tir.inst(r).tag == ryo_core::tir::TirTag::Return)
        })
        .expect("guard if with early return");
    let k_init = loop_body
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::VarDecl)
        .map(|s| tir.var_decl_view(s).initializer)
        .expect("var_decl for k");
    let schedule = &sidecar
        .function(tirs[f_idx].decl)
        .expect("function cleanup artifact")
        .drops;
    assert!(
        !schedule
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == early_return && fp.target == k_init),
        "no epilogue Free for a loop-local declared after the return; schedule = {schedule:?}"
    );
    assert!(
        schedule.iter().any(|fp| fp.target == k_init),
        "k's real last-use Free must still exist; schedule = {schedule:?}"
    );
}

#[test]
fn temp_last_use_inside_loop_not_reanchored() {
    // Guard: an anonymous temp consumed inside the loop body must
    // keep its per-iteration Free (each iteration allocates a fresh
    // value) — the re-anchor applies only to named pre-branch
    // bindings.
    use ryo_core::span::Span;
    use ryo_core::tir::{ParamMode, TirBuilder};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let int_ty = pool.int();
    let void = pool.void();
    let main = pool.intern_str("main");
    let i = pool.intern_str("i");
    let int_to_str = pool.intern_str("int_to_str");
    let print = pool.intern_str("print");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let zero = tb.int_const(0, int_ty, span);
    let three = tb.int_const(3, int_ty, span);
    let induction = test_declare(&mut tb, i, int_ty, false);
    let iv = test_var(&mut tb, i, int_ty, span);
    let call = tb.call(
        DeclId::NONE,
        int_to_str,
        &[iv],
        &[ParamMode::Borrow],
        str_ty,
        span,
    );
    let pr = tb.call(
        DeclId::NONE,
        print,
        &[call],
        &[ParamMode::Borrow],
        void,
        span,
    );
    let fr = test_for_range(&mut tb, induction, zero, three, &[pr], void, span);
    let tir = tb.finish(&[fr]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        !sc.drops
            .iter()
            .any(|fp| fp.position.anchor_inst().unwrap() == fr),
        "a loop-local temp must keep its per-iteration Free, not move to the loop anchor; schedule = {:?}",
        sc.drops
    );
    assert!(
        sc.drops
            .iter()
            .any(|fp| fp.target == call && fp.position.anchor_inst().unwrap() == pr),
        "the temp's Free stays anchored after its consumer; schedule = {:?}",
        sc.drops
    );
}

#[test]
fn conditional_dead_reassign_gated_on_real_else() {
    // `if c: s = "b" else: <no reassign>` with s unread after —
    // the drop must name the REAL else arm's Flow IR block.
    use ryo_core::span::Span;
    use ryo_core::tir::{ParamMode, TirBuilder};
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let s = pool.intern_str("s");
    let print = pool.intern_str("print");
    let span = Span::EMPTY;
    let mut tb = TirBuilder::new(main, vec![], void, span);
    let lit_a = tb.str_const(pool.intern_str("a"), str_ty, span);
    let decl = test_var_decl(&mut tb, s, false, str_ty, lit_a, span);
    let cond = tb.bool_const(true, bool_ty, span);
    let lit_b = tb.str_const(pool.intern_str("b"), str_ty, span);
    let asg = test_assign(&mut tb, s, str_ty, lit_b, span);
    let lit_x = tb.str_const(pool.intern_str("x"), str_ty, span);
    let pr = tb.call(
        DeclId::NONE,
        print,
        &[lit_x],
        &[ParamMode::Borrow],
        void,
        span,
    );
    let if_s = tb.if_stmt(cond, &[asg], &[], Some(&[pr]), void, span);
    let tir = tb.finish(&[decl, if_s]);
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let sc = take_function_sidecar(&mut sidecar, tir.decl);
    let flow = build_flow(&tir, &pool);
    let arm_blocks = flow.branch_arm_blocks(if_s);
    let drops: Vec<_> = sc.drops.iter().filter(|d| d.target == lit_a).collect();
    assert_eq!(drops.len(), 1, "expected one exit drop; got {:?}", sc.drops);
    assert!(
        matches!(
            drops[0].position,
            DropPosition::PreTerminator { block } if block == arm_blocks.else_block
        ),
        "the drop must name the else arm's block {:?}; got {:?}",
        arm_blocks.else_block,
        drops[0].position
    );
}

#[test]
fn last_use_in_loop_condition_comparison_anchors_after_loop() {
    // A heap str scanned by a slice comparison in a loop-body `if`
    // condition: the owner's last use sits in a CONDITION, which still
    // counts as inside the loop — the Free must anchor after the whole
    // `while`, not after the in-loop read (which fires mid-loop).
    let src = "fn main():\n\tmut s: str = \"\"\n\tfor i in range(0, 8):\n\t\tstr_push(&s, \"fox \")\n\tmut i = 0\n\tmut count = 0\n\twhile i + 3 <= s.len():\n\t\tif s[i:i+3] == \"fox\":\n\t\t\tcount += 1\n\t\ti += 1\n\tassert(count == 8, \"count\")\n";
    let (diags, sidecar, tirs, _pool) = check_src_full(src);
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].code, DiagCode::DeadStore);
    assert_eq!(diags[0].message, "value `i` is declared but never used");
    let tir = &tirs[0];
    let body = tir.body_stmts();
    let s_init = body
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::VarDecl)
        .map(|s| tir.var_decl_view(s).initializer)
        .expect("var_decl for s");
    let while_stmt = body
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::WhileLoop)
        .expect("while loop stmt");
    let frees_for_s: Vec<_> = sidecar
        .function(tirs[0].decl)
        .unwrap()
        .drops
        .iter()
        .filter(|fp| fp.target == s_init)
        .collect();
    assert_eq!(
        frees_for_s.len(),
        1,
        "exactly one Free for s's owner; got: {:?}",
        sidecar
            .function(tirs[0].decl)
            .expect("function cleanup artifact")
            .drops
    );
    assert_eq!(
        frees_for_s[0].position.anchor_inst().unwrap(),
        while_stmt,
        "Free must anchor after the while loop, not inside it"
    );
}

#[test]
fn last_use_in_inline_assert_counts_as_use() {
    // `assert(s.len() == ...)` desugars to ExprStmt(IfStmt); the read
    // inside the desugared condition must be walked: no W0001 for s, and
    // the owner's single Free anchors after the desugared if — never a
    // dead-store Free after the build loop.
    let src = "fn main():\n\tmut s: str = \"\"\n\tfor i in range(0, 25):\n\t\ts = s + \"fox \"\n\tassert(s.len() == 100, \"len\")\n\tprint(\"ok\\n\")\n";
    let (diags, sidecar, tirs, flows, _pool) = check_src_full_with_flows(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.code == DiagCode::DeadStore && d.message.contains("`s`")),
        "assert-condition read must count as a use; got: {diags:?}"
    );
    let tir = &tirs[0];
    let flow = &flows[0];
    let body = tir.body_stmts();
    let s_declaration = body
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::VarDecl)
        .expect("var_decl for s");
    let s_init = tir.var_decl_view(s_declaration).initializer;
    let s_home = flow.local_of_decl(s_declaration).expect("s home");
    // The desugared assert: an ExprStmt whose operand is an IfStmt.
    let assert_if = body
        .iter()
        .find_map(|s| {
            if tir.inst(s).tag != ryo_core::tir::TirTag::ExprStmt {
                return None;
            }
            match tir.inst(s).data {
                ryo_core::tir::TirData::UnOp(o)
                    if tir.inst(o).tag == ryo_core::tir::TirTag::IfStmt =>
                {
                    Some(o)
                }
                _ => None,
            }
        })
        .expect("desugared assert if");
    // The owner's Free must use current-home storage after the loop's
    // reassignments, so it cannot release an already-displaced buffer.
    let schedule = &sidecar
        .function(tirs[0].decl)
        .expect("function cleanup artifact")
        .drops;
    assert!(
        schedule
            .iter()
            .all(|fp| fp.target != s_init || fp.binding == Some(s_home)),
        "s's owner may only release its actual home after reassignment: {schedule:?}"
    );
    let after_assert: Vec<_> = schedule
        .iter()
        .filter(|fp| {
            fp.binding == Some(s_home) && fp.position.anchor_inst() == Some(assert_if.into())
        })
        .collect();
    assert_eq!(
        after_assert.len(),
        1,
        "exactly one drop for s's home must anchor after the desugared assert if; got: {schedule:?}"
    );
}

#[test]
fn cond_temp_free_anchors_after_if() {
    // A heap temp produced in an if's main condition exists on every
    // path through the branch — its Free must anchor after the if (so
    // codegen emits it in the merge block), not after the consumer
    // inside the condition, where the end-of-statement sweep fires it
    // inside the taken arm only and leaks on every not-taken path.
    let src = "fn main():\n\tmut p: str = \"f\"\n\tp = p + \"o\"\n\tif p + \"x\" == \"fox\":\n\t\tprint(\"y\\n\")\n\telse:\n\t\tprint(\"n\\n\")\n";
    let (diags, sidecar, tirs, _pool) = check_src_full(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.severity == ryo_core::diag::Severity::Error)
    );
    let tir = &tirs[0];
    let if_stmt = tir
        .body_stmts()
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::IfStmt)
        .expect("if stmt");
    // The anonymous `p + "x"` concat is the comparison's left operand.
    let cond = tir.if_stmt_view(if_stmt).cond;
    let concat = match tir.inst(cond).data {
        ryo_core::tir::TirData::BinOp { lhs, .. } => lhs,
        other => panic!("expected str_eq BinOp cond, got {:?}", other),
    };
    assert_eq!(tir.inst(concat).tag, ryo_core::tir::TirTag::StrConcat);
    let frees: Vec<_> = sidecar
        .function(tirs[0].decl)
        .unwrap()
        .drops
        .iter()
        .filter(|fp| fp.target == concat)
        .collect();
    assert_eq!(
        frees.len(),
        1,
        "exactly one Free for the cond temp; got: {:?}",
        sidecar
            .function(tirs[0].decl)
            .expect("function cleanup artifact")
            .drops
    );
    assert_eq!(
        frees[0].position.anchor_inst().unwrap(),
        if_stmt,
        "cond temp Free must anchor after the if statement"
    );
}

#[test]
fn compound_assign_rhs_method_call_counts_as_use() {
    // `total += t.len()` reads `t` through the method-call receiver —
    // the CompoundAssign walk must visit its RHS so the read clears
    // t's dead-store entry: no W0001, and t is still freed at last use.
    let src = "fn main():\n\tmut total = 0\n\tfor i in range(0, 10):\n\t\tt = int_to_str(i) + \"!\"\n\t\ttotal += t.len()\n\tprint(\"ok\\n\")\n";
    let (diags, sidecar, tirs, _pool) = check_src_full(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.code == DiagCode::DeadStore && d.message.contains("`t`")),
        "method-call receiver read must count as a use; got: {diags:?}"
    );
    let tir = &tirs[0];
    let body = tir.body_stmts();
    let loop_stmt = body
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::ForRange)
        .expect("for-range stmt");
    let loop_body = tir.for_range_view(loop_stmt).body;
    let t_init = loop_body
        .iter()
        .find(|&s| tir.inst(s).tag == ryo_core::tir::TirTag::VarDecl)
        .map(|s| tir.var_decl_view(s).initializer)
        .expect("var_decl for t");
    let frees_for_t: Vec<_> = sidecar
        .function(tirs[0].decl)
        .unwrap()
        .drops
        .iter()
        .filter(|fp| fp.target == t_init)
        .collect();
    assert_eq!(
        frees_for_t.len(),
        1,
        "exactly one Free for t's owner; got: {:?}",
        sidecar
            .function(tirs[0].decl)
            .expect("function cleanup artifact")
            .drops
    );
}

fn assert_anonymous_completion_release(
    flow: &ryo_core::flow::Flow,
    cleanup: &FunctionSidecar,
    pool: &InternPool,
    producer: ryo_core::tir::TirRef,
    branch: ryo_core::tir::TirRef,
) {
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "conditional cleanup must be complete: {cleanup:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(flow, cleanup, pool)
        .expect("conditional cleanup must resolve");
    let producer = ValueId::from_tir(producer);
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| cleanup.drops[release.drop].target == producer)
        .collect();
    assert_eq!(
        releases.len(),
        1,
        "one completion release must cover every path: {:?}",
        plan.releases
    );
    assert_eq!(
        releases[0].storage,
        ryo_core::flow::cleanup::ReleaseStorage::Value(producer)
    );
    let expected =
        match ryo_core::flow::fire_points::FirePoints::new(flow).resolve(DropPosition::AfterStep {
            inst: ValueId::from_tir(branch),
        }) {
            ryo_core::flow::fire_points::FireVerdict::Resolved(point) => point,
            ryo_core::flow::fire_points::FireVerdict::ResolvedPerArm(points)
                if points.len() == 1 =>
            {
                points[0]
            }
            other => panic!("conditional completion must have one exact point: {other:?}"),
        };
    assert_eq!(releases[0].point, expected);
}

#[test]
fn anonymous_match_scrutinee_releases_at_join() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], void, span);
    let left = builder.str_const(pool.intern_str("anonymous heap payload"), str_ty, span);
    let right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let producer = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
    let placeholder = builder.str_const(pool.intern_str("placeholder"), str_ty, span);
    let other = builder.str_const(pool.intern_str("other"), str_ty, span);
    let consumer = builder.binary(TirTag::StrCmpEq, bool_ty, placeholder, other, span);
    let match_ = builder.match_expr(
        producer,
        void,
        &[
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Str(
                    pool.intern_str("anonymous heap payload with storage"),
                ),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[consumer]),
            },
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Wildcard,
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[]),
            },
        ],
        span,
    );
    let tir = builder.finish(&[match_]);
    let original = build_flow(&tir, &pool);
    let flow = original
        .transform()
        .replace_value(
            ValueId::from_tir(consumer),
            ryo_core::tir::TirData::BinOp {
                lhs: ValueId::from_tir(producer),
                rhs: ValueId::from_tir(other),
            },
        )
        .finish(&pool)
        .expect("anonymous scrutinee borrow must publish");
    flow.require_available(&pool)
        .expect("the scrutinee dominates every arm");
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let cleanup = sidecar.function(tir.decl).expect("scrutinee cleanup");
    assert_anonymous_completion_release(&flow, cleanup, &pool, producer, match_);
    assert!(
        cleanup.drops.iter().any(|drop| {
            drop.target == producer
                && drop.position
                    == DropPosition::AfterStep {
                        inst: ValueId::from_tir(match_),
                    }
        }),
        "the scrutinee release must use the match completion anchor: {:?}",
        cleanup.drops
    );
}

#[test]
fn anonymous_if_condition_releases_at_join() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], void, span);
    let left = builder.str_const(pool.intern_str("anonymous heap payload"), str_ty, span);
    let right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let producer = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
    let other = builder.str_const(pool.intern_str("other"), str_ty, span);
    let condition = builder.binary(TirTag::StrCmpEq, bool_ty, producer, other, span);
    let placeholder = builder.str_const(pool.intern_str("placeholder"), str_ty, span);
    let comparison_other = builder.str_const(pool.intern_str("comparison other"), str_ty, span);
    let consumer = builder.binary(
        TirTag::StrCmpEq,
        bool_ty,
        placeholder,
        comparison_other,
        span,
    );
    let if_ = builder.if_stmt(condition, &[consumer], &[], Some(&[]), void, span);
    let tir = builder.finish(&[if_]);
    let original = build_flow(&tir, &pool);
    let flow = original
        .transform()
        .replace_value(
            ValueId::from_tir(consumer),
            ryo_core::tir::TirData::BinOp {
                lhs: ValueId::from_tir(producer),
                rhs: ValueId::from_tir(comparison_other),
            },
        )
        .finish(&pool)
        .expect("anonymous condition borrow must publish");
    flow.require_available(&pool)
        .expect("the condition dominates every arm");
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let cleanup = sidecar.function(tir.decl).expect("condition cleanup");
    assert_anonymous_completion_release(&flow, cleanup, &pool, producer, if_);
}

#[test]
fn anonymous_arm_local_producer_stays_in_arm() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let view_ty = pool.str_view();
    let void = pool.void();
    let main = pool.intern_str("main");
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], void, span);
    let scrutinee = builder.bool_const(true, bool_ty, span);
    let left = builder.str_const(pool.intern_str("anonymous heap payload"), str_ty, span);
    let right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let producer = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
    let consumer = builder.to_view(producer, view_ty, span);
    let match_ = builder.match_expr(
        scrutinee,
        void,
        &[
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[consumer]),
            },
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[]),
            },
        ],
        span,
    );
    let tir = builder.finish(&[match_]);
    let flow = build_flow(&tir, &pool);
    flow.require_available(&pool)
        .expect("arm-local production must be available");
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let cleanup = sidecar.function(tir.decl).expect("arm-local cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "arm-local cleanup must be complete: {cleanup:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, &pool)
        .expect("arm-local cleanup must resolve");
    let producer = ValueId::from_tir(producer);
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| cleanup.drops[release.drop].target == producer)
        .collect();
    assert_eq!(releases.len(), 1, "arm-local producer must release once");
    assert_eq!(
        releases[0].position,
        DropPosition::AfterStep {
            inst: ValueId::from_tir(consumer),
        },
        "the arm-local producer must retain its arm anchor"
    );
    let join = flow
        .terms
        .iter()
        .find_map(|term| match *term {
            ryo_core::flow::Terminator::Switch { join, .. } => join,
            _ => None,
        })
        .expect("match join");
    assert_ne!(
        releases[0].point,
        ryo_core::flow::fire_points::FirePoint {
            block: join,
            ordinal: 0
        },
        "an arm-local producer must not move to the join"
    );
}

#[test]
fn if_condition_match_preserves_structural_ancestry() {
    let mut pool = ryo_core::types::InternPool::new();
    let main = pool.intern_str("main");
    let bool_ty = pool.bool_();
    let void = pool.void();
    let mut builder =
        ryo_core::tir::TirBuilder::new(main, vec![], void, ryo_core::span::Span::EMPTY);
    let scrutinee = builder.bool_const(true, bool_ty, ryo_core::span::Span::EMPTY);
    let arm_true = builder.bool_const(true, bool_ty, ryo_core::span::Span::EMPTY);
    let arm_false = builder.bool_const(false, bool_ty, ryo_core::span::Span::EMPTY);
    let match_inst = builder.match_expr(
        scrutinee,
        bool_ty,
        &[
            ryo_core::tir::TypedMatchArm {
                span: ryo_core::span::Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(arm_true),
            },
            ryo_core::tir::TypedMatchArm {
                span: ryo_core::span::Span::EMPTY,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Expr(arm_false),
            },
        ],
        ryo_core::span::Span::EMPTY,
    );
    let if_inst = builder.if_stmt(
        match_inst,
        &[],
        &[],
        None,
        void,
        ryo_core::span::Span::EMPTY,
    );
    let tir = builder.finish(&[if_inst]);
    let flow = build_flow(&tir, &pool);
    let arm_value = flow
        .values()
        .match_view(ValueId::from_tir(match_inst))
        .arms()
        .find_map(|arm| match arm.body {
            ryo_core::tir::MatchBodyView::Expr(value) => Some(value),
            _ => None,
        })
        .expect("value-producing arm");
    let regions = FlowRegions::new(&flow);
    assert_eq!(
        regions.outermost_branch_of(arm_value),
        Some(ValueId::from_tir(if_inst)),
        "the IfStmt must be the outer structural branch"
    );
    assert_eq!(
        regions.innermost_branch_of(arm_value),
        Some(ValueId::from_tir(match_inst)),
        "the value-producing Match must be the inner structural branch"
    );
}

#[test]
fn final_loop_root_anchors_cleanup_instead_of_dead_continuation() {
    let src = "fn main():\n\tvalue = \"heap payload that needs cleanup\" + \"!\"\n\tprint(value)\n\twhile true:\n\t\tbreak\n\t\t0\n";
    let (diags, sidecar, tirs, flows, _context) = check_src_full_with_flows(src);
    assert!(
        diags
            .iter()
            .all(|diag| diag.severity != ryo_core::diag::Severity::Error),
        "dead continuation must be accepted: {diags:?}"
    );
    let tir = &tirs[0];
    let flow = &flows[0];
    let loop_inst = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| tir.inst(r).tag == TirTag::WhileLoop)
        .expect("final loop");
    assert_eq!(
        FlowRegions::new(flow).last_body_value(),
        Some(ValueId::from_tir(loop_inst)),
        "the loop root must be the final top-level body anchor"
    );
    let dead_statement = (1..tir.instructions.len() as u32)
        .map(TirRef::from_raw)
        .find(|&r| {
            tir.inst(r).tag == TirTag::ExprStmt
                && flow
                    .step_block_of(r)
                    .is_some_and(|block| flow.blocks[block.0 as usize].unreachable)
        })
        .expect("unreachable expression statement");
    let cleanup = sidecar.function(tir.decl).expect("loop cleanup");
    assert!(
        cleanup
            .drops
            .iter()
            .all(|drop| { drop.position.anchor_inst() != Some(ValueId::from_tir(dead_statement)) }),
        "fallback cleanup must not use the dead continuation: {:?}",
        cleanup.drops
    );
}

#[test]
fn outer_arm_producer_releases_at_inner_match_join() {
    let mut pool = InternPool::new();
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let main = pool.intern_str("main");
    let borrow = pool.intern_str("borrow");
    let span = ryo_core::span::Span::EMPTY;
    let mut builder = ryo_core::tir::TirBuilder::new(main, vec![], void, span);
    let outer_scrutinee = builder.bool_const(true, bool_ty, span);
    let left = builder.str_const(pool.intern_str("anonymous heap payload"), str_ty, span);
    let right = builder.str_const(pool.intern_str(" with storage"), str_ty, span);
    let producer = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
    let shared = builder.call(
        ryo_core::declaration::DeclId::NONE,
        borrow,
        &[producer],
        &all_borrow(&[producer]),
        void,
        span,
    );
    let inner_scrutinee = builder.bool_const(true, bool_ty, span);
    let first_placeholder = builder.str_const(pool.intern_str("first placeholder"), str_ty, span);
    let first_other = builder.str_const(pool.intern_str("first other"), str_ty, span);
    let first = builder.binary(
        TirTag::StrCmpEq,
        bool_ty,
        first_placeholder,
        first_other,
        span,
    );
    let second_placeholder = builder.str_const(pool.intern_str("second placeholder"), str_ty, span);
    let second_other = builder.str_const(pool.intern_str("second other"), str_ty, span);
    let second = builder.binary(
        TirTag::StrCmpEq,
        bool_ty,
        second_placeholder,
        second_other,
        span,
    );
    let inner = builder.match_expr(
        inner_scrutinee,
        void,
        &[
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[first]),
            },
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[second]),
            },
        ],
        span,
    );
    let outer = builder.match_expr(
        outer_scrutinee,
        void,
        &[
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Bool(true),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[shared, inner]),
            },
            ryo_core::tir::TypedMatchArm {
                span,
                discriminant: ryo_core::tir::Discriminant::Bool(false),
                bindings: &[],
                guards: &[],
                body: ryo_core::tir::TypedMatchBody::Stmts(&[]),
            },
        ],
        span,
    );
    let tir = builder.finish(&[outer]);
    let original = build_flow(&tir, &pool);
    let flow = original
        .transform()
        .replace_value(
            ValueId::from_tir(first),
            ryo_core::tir::TirData::BinOp {
                lhs: ValueId::from_tir(producer),
                rhs: ValueId::from_tir(first_other),
            },
        )
        .replace_value(
            ValueId::from_tir(second),
            ryo_core::tir::TirData::BinOp {
                lhs: ValueId::from_tir(producer),
                rhs: ValueId::from_tir(second_other),
            },
        )
        .finish(&pool)
        .expect("outer-arm producer must publish");
    flow.require_available(&pool)
        .expect("the outer-arm producer dominates both inner arms");
    let mut sink = ryo_core::diag::DiagSink::new();
    let sidecar = check_flow(&flow, &pool, &mut sink);
    assert!(!sink.has_errors(), "{:?}", sink.into_diags());
    let cleanup = sidecar.function(tir.decl).expect("nested match cleanup");
    if cfg!(debug_assertions) {
        assert_eq!(
            cleanup.validation_outcome(),
            ryo_core::ownership::ValidationOutcome::Complete,
            "nested match cleanup must be complete: {cleanup:?}"
        );
    }
    let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(&flow, cleanup, &pool)
        .expect("nested match cleanup must resolve");
    let producer = ValueId::from_tir(producer);
    let releases: Vec<_> = plan
        .releases
        .iter()
        .filter(|release| cleanup.drops[release.drop].target == producer)
        .collect();
    assert_eq!(
        releases.len(),
        1,
        "the inner completion must release the outer-arm producer once: {:?}",
        plan.releases
    );
    assert_eq!(
        releases[0].storage,
        ryo_core::flow::cleanup::ReleaseStorage::Value(producer)
    );
    assert_eq!(
        releases[0].position,
        DropPosition::AfterStep {
            inst: ValueId::from_tir(inner),
        },
        "the producer must use the inner match completion anchor"
    );
    let join = |match_inst| {
        flow.terms.iter().find_map(|term| match *term {
            ryo_core::flow::Terminator::Switch {
                match_inst: candidate,
                join,
                ..
            } if candidate == ValueId::from_tir(match_inst) => join,
            _ => None,
        })
    };
    let inner_join = join(inner).expect("inner match join");
    let outer_join = join(outer).expect("outer match join");
    assert_eq!(
        releases[0].point,
        ryo_core::flow::fire_points::FirePoint {
            block: inner_join,
            ordinal: 0,
        },
        "the release must fire at the inner join"
    );
    assert_ne!(
        releases[0].point,
        ryo_core::flow::fire_points::FirePoint {
            block: outer_join,
            ordinal: 0,
        },
        "the outer-arm producer must not release at the outer join"
    );
}

#[test]
fn match_exit_dedup_preserves_preceding_block_positioned_drops() {
    use ryo_core::flow::{DropOp, DropPosition};
    use ryo_core::span::Span;
    use ryo_core::tir::{Discriminant, TirBuilder, TypedMatchArm, TypedMatchBody};
    use std::collections::HashMap;

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let int = pool.int();
    let void = pool.void();
    let span = Span::EMPTY;
    let mut builder = TirBuilder::new(main, vec![], void, span);
    let initial = builder.str_const(pool.intern_str("heap storage"), str_ty, span);
    let declaration = test_var_decl(
        &mut builder,
        pool.intern_str("s"),
        false,
        str_ty,
        initial,
        span,
    );
    let scrutinee = builder.int_const(0, int, span);
    let read = test_var(&mut builder, pool.intern_str("s"), str_ty, span);
    let print = builder.call(
        DeclId::NONE,
        pool.intern_str("print"),
        &[read],
        &all_borrow(&[read]),
        void,
        span,
    );
    let match_inst = builder.match_expr(
        scrutinee,
        void,
        &[TypedMatchArm {
            span,
            discriminant: Discriminant::Wildcard,
            bindings: &[],
            guards: &[],
            body: TypedMatchBody::Stmts(&[print]),
        }],
        span,
    );
    let tir = builder.finish(&[declaration, match_inst]);
    let flow = build_flow(&tir, &pool);
    let home = flow.local_of_decl(declaration).expect("local home");
    let block_drop = |block| DropOp {
        position: DropPosition::BlockStart { block },
        target: declaration.into(),
        binding: Some(home),
        span,
    };
    let match_drop = || DropOp {
        position: DropPosition::AfterStep {
            inst: match_inst.into(),
        },
        target: read.into(),
        binding: None,
        span,
    };
    let mut sidecar = FunctionSidecar::new(main, flow.values().len());
    sidecar.drops = vec![
        block_drop(flow.entry),
        block_drop(flow.entry),
        match_drop(),
        match_drop(),
    ];
    let regions = FlowRegions::new(&flow);
    let order: Vec<_> = std::iter::once(0)
        .chain(
            (1..flow.values().len() as u32)
                .map(|raw| flow.order_of(ValueId::from_raw(raw)).unwrap_or(0)),
        )
        .collect();
    let decl_of_init = HashMap::from([(ValueId::from_tir(read), ValueId::from_tir(declaration))]);
    exit_frees::suppress_redundant_exit_frees(
        &regions,
        &flow,
        &Ownership::default(),
        &mut sidecar,
        &order,
        &decl_of_init,
        &HashMap::new(),
        &HashMap::new(),
    );

    assert_eq!(
        sidecar
            .drops
            .iter()
            .filter(|drop| matches!(drop.position, DropPosition::BlockStart { .. }))
            .count(),
        2,
        "both block-positioned drops must remain: {:?}",
        sidecar.drops
    );
    assert_eq!(
        sidecar
            .drops
            .iter()
            .filter(|drop| drop.position.anchor_inst() == Some(match_inst.into()))
            .count(),
        1,
        "only the duplicate match-exit drop must be removed: {:?}",
        sidecar.drops
    );
}

#[test]
fn sibling_arm_release_does_not_suppress_break_cleanup() {
    use ryo_core::flow::{DropOp, DropPosition};
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;
    use std::collections::HashMap;

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let span = Span::EMPTY;
    let mut builder = TirBuilder::new(main, vec![], void, span);
    let initial = builder.str_const(pool.intern_str("heap storage"), str_ty, span);
    let declaration = test_var_decl(
        &mut builder,
        pool.intern_str("s"),
        false,
        str_ty,
        initial,
        span,
    );
    let loop_condition = builder.bool_const(true, bool_ty, span);
    let break_inst = builder.break_stmt(void, span);
    let loop_inst = builder.while_loop(loop_condition, &[break_inst], void, span);
    let read = test_var(&mut builder, pool.intern_str("s"), str_ty, span);
    let print = builder.call(
        DeclId::NONE,
        pool.intern_str("print"),
        &[read],
        &all_borrow(&[read]),
        void,
        span,
    );
    let outer_condition = builder.bool_const(true, bool_ty, span);
    let outer = builder.if_stmt(
        outer_condition,
        &[loop_inst],
        &[],
        Some(&[print]),
        void,
        span,
    );
    let tir = builder.finish(&[declaration, outer]);
    let flow = build_flow(&tir, &pool);
    let mut sidecar = FunctionSidecar::new(main, flow.values().len());
    sidecar.drops = vec![
        DropOp {
            position: DropPosition::AfterStep {
                inst: break_inst.into(),
            },
            target: declaration.into(),
            binding: None,
            span,
        },
        DropOp {
            position: DropPosition::AfterStep { inst: read.into() },
            target: read.into(),
            binding: None,
            span,
        },
    ];
    let regions = FlowRegions::new(&flow);
    let order: Vec<_> = std::iter::once(0)
        .chain(
            (1..flow.values().len() as u32)
                .map(|raw| flow.order_of(ValueId::from_raw(raw)).unwrap_or(0)),
        )
        .collect();
    let decl_of_init = HashMap::from([(ValueId::from_tir(read), ValueId::from_tir(declaration))]);
    exit_frees::canonicalize_current_home_releases(
        &regions,
        &flow,
        &Ownership::default(),
        &order,
        &mut sidecar,
        &decl_of_init,
        &HashMap::new(),
        &HashMap::new(),
    );

    assert!(
        sidecar.drops.iter().any(|drop| {
            drop.position
                == DropPosition::AfterStep {
                    inst: break_inst.into(),
                }
        }),
        "a release in the sibling arm cannot cover the break path: {:?}",
        sidecar.drops
    );
}

#[test]
fn bare_heap_call_result_releases_each_loop_iteration() {
    use ryo_core::span::Span;
    use ryo_core::tir::TirBuilder;

    let mut pool = InternPool::new();
    let main = pool.intern_str("main");
    let str_ty = pool.str_();
    let bool_ty = pool.bool_();
    let void = pool.void();
    let span = Span::EMPTY;
    let mut builder = TirBuilder::new(main, vec![], void, span);
    let call = builder.call(
        DeclId::NONE,
        pool.intern_str("int_to_str"),
        &[],
        &[],
        str_ty,
        span,
    );
    let condition = builder.bool_const(true, bool_ty, span);
    let loop_inst = builder.while_loop(condition, &[call], void, span);
    let tir = builder.finish(&[loop_inst]);
    assert_eq!(
        ryo_core::flow::Flow::build(&tir, &pool)
            .uses_of(call.into())
            .len(),
        0,
        "the bare call must have no consumers"
    );
    let mut sink = DiagSink::new();
    let mut sidecar = check(
        std::slice::from_ref(&tir),
        &[ryo_core::flow::Flow::build(&tir, &pool)],
        &pool,
        &mut sink,
    );
    let schedule = take_function_sidecar(&mut sidecar, tir.decl);
    assert!(
        schedule.drops.iter().any(|drop| drop.target == call),
        "a discarded heap-producing root call must be released per iteration: {:?}",
        schedule.drops
    );
}
