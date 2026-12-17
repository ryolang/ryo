//! Same-name shadow bindings vs the outer binding's cleanup: the
//! free-schedule side of the taken-arm reseat + shadow double-free/leak
//! (the codegen redirect side lives in ryo-backend/src/codegen/frees.rs).

use super::super::*;
use super::common::*;

#[test]
fn shadow_scope_dead_reseat_mints_no_outer_dead_drop() {
    // The mirror composition: TAKEN-arm reseat of the outer binding,
    // read once, then a same-named shadow scope whose own reseat value
    // is never read (dead store). The shadow's dead reseat value is a
    // different BINDING: honoring the if's reseat record against it
    // minted an arm-exit drop targeting the OUTER binding's home
    // slot — a slot the outer owner's last-use Free (which redirects
    // through that slot) already released. The drop double-freed the
    // slot's current buffer on every path where it fired. No
    // arm-exit drop may target the outer owner here.
    let src = "fn main():\n\tmut x = \"outer_a\"\n\tif true:\n\t\tx = \"outer_b\"\n\tprint(x)\n\tif true:\n\t\tmut x = \"s0\"\n\t\tx = \"s1\"\n\tprint(\"end\")\n";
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
    assert!(
        sc.drops.iter().any(|fp| fp.target == outer_init),
        "outer owner must keep its last-use Free: {:?}",
        sc.drops
    );
    assert!(
        !pre_terminator_drops(&sc)
            .iter()
            .any(|d| d.target == outer_init),
        "the shadow binding's dead reseat value must not mint a dead \
         drop against the outer owner's home slot: {:?}",
        sc.drops
    );
}

#[test]
fn arm_reseat_then_shadow_keeps_fallthrough_drop() {
    // The assignment replaces the outer owner before the declaration
    // shadows it. The fall-through path must still release the outer owner.
    let src = "fn main():\n\tmut x = \"a\"\n\tif true:\n\t\tx = \"b\"\n\t\tmut x = \"c\"\n\tprint(\"end\")\n";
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
    assert_eq!(
        pre_terminator_drops(&sc)
            .iter()
            .filter(|d| d.target == outer_init)
            .count(),
        1,
        "reseat-then-shadow arm must still mint the pre-branch \
         fall-through drop: {:?}",
        sc.drops
    );
}

#[test]
fn nested_reseat_then_shadow_keeps_fallthrough_drop() {
    // `if c1: if c2: x = "b"; mut x = "c"` — the arm reseats the
    // pre-branch binding inside a NESTED conditional and then shadows
    // the name. The arm scan must descend into the nested body: the
    // reseat belongs to the enclosing arm's record (the nested if's own
    // drop only covers its fall-through), so without the descent the
    // pre-branch buffer "a" leaked whenever the ENCLOSING arm was
    // skipped (64 bytes under Valgrind with heap strings).
    let src = "fn main():\n\tmut x = \"a\"\n\tif true:\n\t\tif true:\n\t\t\tx = \"b\"\n\t\tmut x = \"c\"\n\tprint(\"end\")\n";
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
    assert!(
        sc.drops.iter().any(|d| d.target == outer_init),
        "nested reseat-then-shadow arm must still mint the pre-branch \
         fall-through drop: {:?}",
        sc.drops
    );
}

#[test]
fn conditional_dead_reassign_still_minted_for_same_binding() {
    // Binding-aware honoring must not weaken the genuine shape: a dead
    // reseat of the SAME binding still honors the record and drops the
    // pre-branch buffer on the untouched arms.
    let src = "fn main():\n\tmut x = \"a\"\n\tif true:\n\t\tx = \"b\"\n\tprint(\"end\")\n";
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
    assert_eq!(
        pre_terminator_drops(&sc)
            .iter()
            .filter(|d| d.target == outer_init)
            .count(),
        1,
        "same-binding dead reseat must still mint the fall-through drop: {:?}",
        sc.drops
    );
}

#[test]
fn copy_shadow_reassign_preserves_outer_owned_dead_store() {
    let src =
        "fn main():\n\tmut s = \"outer\"\n\tif true:\n\t\tmut s = 1\n\t\ts = 2\n\tprint(\"end\")\n";
    let (diags, mut sidecar, tirs, mut context) = check_src_full(src);
    let pool = context.pool_mut();
    assert_eq!(
        diags
            .iter()
            .filter(|d| d.code == DiagCode::DeadStore)
            .count(),
        2,
        "outer and inner bindings must both warn: {diags:?}"
    );

    let s_name = pool.intern_str("s");
    let outer_init = (1..tirs[0].instructions.len())
        .map(|i| TirRef::from_raw(i as u32))
        .find(|&r| {
            tirs[0].inst(r).tag == TirTag::VarDecl
                && tirs[0].binding_name(tirs[0].var_decl_view(r).id) == s_name
        })
        .map(|r| tirs[0].var_decl_view(r).initializer)
        .expect("outer declaration");
    let sc = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert!(
        sc.drops.iter().any(|d| d.target == outer_init),
        "outer owned value must still be freed: {:?}",
        sc.drops
    );
}
