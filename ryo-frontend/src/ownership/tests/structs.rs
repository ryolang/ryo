use super::super::*;
use super::common::*;

#[test]
fn move_struct_classified() {
    let mut pool = InternPool::new();
    let name = pool.intern_str("Person");
    let id = pool.declare_struct(ryo_core::declaration::DeclId::synthetic(0), name);
    let field_name = pool.intern_str("name");
    let str_ty = pool.str_();
    pool.define_struct(
        id,
        name,
        &[(field_name, str_ty)],
        ryo_core::types::StructFlags::default(),
    );
    assert!(is_move_type(id, &pool));

    let point_name = pool.intern_str("Point");
    let point = pool.declare_struct(ryo_core::declaration::DeclId::synthetic(1), point_name);
    let x = pool.intern_str("x");
    let float_ty = pool.float();
    pool.define_struct(
        point,
        point_name,
        &[(x, float_ty)],
        ryo_core::types::StructFlags::default(),
    );
    assert!(!is_move_type(point, &pool));
}

#[test]
fn struct_holding_str_freed_after_last_use() {
    let src = "struct Person:\n\tname: str\n\nfn main():\n\tp = Person{name=\"alice\"}\n\tx = 1\n";
    let (_diags, mut sidecar, tirs, _pool) = check_src_full(src);
    let f = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert!(!f.drops.is_empty(), "struct with str field must be freed");
}

#[test]
fn moving_str_into_literal_consumes_source() {
    let src = "struct Person:\n\tname: str\n\nfn main():\n\ts = \"alice\"\n\tp = Person{name=s}\n\tt = s\n";
    let diags = check_src(src);
    assert!(
        diags.iter().any(|d| d.code == DiagCode::UseAfterMove),
        "got {:?}",
        diags
    );
}

#[test]
fn move_out_of_field_rejected() {
    let src =
        "struct Person:\n\tname: str\n\nfn main():\n\tp = Person{name=\"alice\"}\n\tn = p.name\n";
    let diags = check_src(src);
    assert!(
        diags.iter().any(|d| d.code == DiagCode::MoveOutOfField),
        "got {:?}",
        diags
    );
}

#[test]
fn field_borrow_freezes_root_during_call() {
    // The trailing `show(q.name)` doubles as the liveness read of `q`
    // (a moved-into binding never read again would be W0001).
    let src = "struct Person:\n\tname: str\n\nfn show(s: str):\n\tprint(s)\n\nfn main():\n\tp = Person{name=\"alice\"}\n\tshow(p.name)\n\tq = p\n\tshow(q.name)\n";
    let diags = check_src(src);
    assert!(
        diags.is_empty(),
        "borrow ends with the call; whole-struct move after is fine: {:?}",
        diags
    );
}

#[test]
fn whole_struct_move_consumes() {
    let src = "struct Person:\n\tname: str\n\nfn main():\n\tp = Person{name=\"alice\"}\n\tq = p\n\tr = p\n";
    let diags = check_src(src);
    assert!(
        diags.iter().any(|d| d.code == DiagCode::UseAfterMove),
        "got {:?}",
        diags
    );
}

#[test]
fn str_field_reassign_frees_old_value() {
    let src = "struct Person:\n\tname: str\n\nfn main():\n\tmut p = Person{name=\"alice\"}\n\tp.name = \"bob\"\n";
    let (diags, mut sidecar, tirs, _pool) = check_src_full(src);
    assert!(diags.is_empty(), "got {:?}", diags);
    let f = take_function_sidecar(&mut sidecar, tirs[0].decl);
    assert!(f.field_free_on_reassign.iter().any(|e| e.is_some()));
}

#[test]
fn field_inout_borrow_accepted() {
    // `inc(&p.x)` on a `mut` root is a valid inout pass (M9): the
    // field borrow is call-scoped, the root stays usable afterwards.
    let src = "struct Point:\n\tx: int\n\ty: int\n\nfn inc(inout v: int):\n\tv += 1\n\nfn main():\n\tmut p = Point{x=1, y=2}\n\tinc(&p.x)\n\tq = p.y\n";
    let diags = check_src(src);
    assert_eq!(diags.len(), 1, "got {diags:?}");
    assert_eq!(diags[0].code, DiagCode::DeadStore);
    assert_eq!(diags[0].message, "value `q` is declared but never used");
}

#[test]
fn two_field_inout_borrows_same_root_rejected() {
    // set2(&p.x, &p.y) — distinct fields, but ONE root owner: two
    // mutable borrows of it in the same call (Rule 7 case 1).
    let src = "struct Point:\n\tx: int\n\ty: int\n\nfn set2(inout a: int, inout b: int):\n\ta = b\n\nfn main():\n\tmut p = Point{x=1, y=2}\n\tset2(&p.x, &p.y)\n";
    let diags = check_src(src);
    let count = diags
        .iter()
        .filter(|d| d.code == DiagCode::MutableAliasingViolation)
        .count();
    assert_eq!(count, 1, "got {diags:?}");
}

#[test]
fn field_inout_plus_whole_struct_borrow_rejected() {
    // f(&p.x, p) — a mutable borrow of the root via the field plus an
    // immutable borrow of the whole struct (Rule 7 case 2).
    let src = "struct Point:\n\tx: int\n\ty: int\n\nfn f(inout a: int, q: Point):\n\ta = q.y\n\nfn main():\n\tmut p = Point{x=1, y=2}\n\tf(&p.x, p)\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::MutableAliasingViolation),
        "got {diags:?}"
    );
}

#[test]
fn field_inout_plus_whole_struct_move_rejected() {
    // f(&p.name, p) with a move-mode param — mutable borrow of the
    // root via the field plus a whole-struct move (Rule 7 case 3).
    let src = "struct Person:\n\tname: str\n\nfn f(inout s: str, move q: Person):\n\tprint(s)\n\nfn main():\n\tmut p = Person{name=\"alice\"}\n\tf(&p.name, p)\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::MutableAliasingViolation),
        "got {diags:?}"
    );
}

#[test]
fn field_inout_rule7_names_root_binding() {
    // E0032 must name the root binding `p`, not the generic "value".
    let src = "struct Point:\n\tx: int\n\ty: int\n\nfn set2(inout a: int, inout b: int):\n\ta = b\n\nfn main():\n\tmut p = Point{x=1, y=2}\n\tset2(&p.x, &p.y)\n";
    let diags = check_src(src);
    let msg = &diags
        .iter()
        .find(|d| d.code == DiagCode::MutableAliasingViolation)
        .expect("E0032 must fire")
        .message;
    assert!(msg.contains("`p`"), "E0032 must name `p`; got: {msg}");
}

#[test]
fn inout_field_and_copy_field_read_same_root_rejected() {
    // f(&p.x, p.y) — inout borrow of the root via a field plus a
    // Copy-typed field read of the same root in one call. The coarse
    // root-freeze rule (an `inout` of any field borrows the whole
    // struct for the call) must flag it, same as f(&p.x, p).
    let src = "struct Point:\n\tx: float\n\ty: float\n\nfn f(inout a: float, b: float):\n\ta += b\n\nfn main():\n\tmut p = Point{x=1.0, y=2.0}\n\tf(&p.x, p.y)\n\tprint(float_to_str(p.x))\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::MutableAliasingViolation),
        "expected E0032 MutableAliasingViolation; got {diags:?}"
    );
}

#[test]
fn inout_field_and_copy_field_read_different_roots_ok() {
    // f(&p.x, q.y) — different roots, no overlap: must NOT fire.
    let src = "struct Point:\n\tx: float\n\ty: float\n\nfn f(inout a: float, b: float):\n\ta += b\n\nfn main():\n\tmut p = Point{x=1.0, y=2.0}\n\tq = Point{x=3.0, y=4.0}\n\tf(&p.x, q.y)\n\tprint(float_to_str(p.x))\n";
    let diags = check_src(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.code == DiagCode::MutableAliasingViolation),
        "no E0032 expected for different roots; got {diags:?}"
    );
}

#[test]
fn inout_field_and_copy_field_read_inside_compound_expr_rejected() {
    // f(&p.x, p.y + 1.0) — the Copy field read of root p is nested in a
    // compound expression, not the top-level arg. Rule 7 must still
    // discover it and collide with the inout borrow of the same root.
    let src = "struct Point:\n\tx: float\n\ty: float\n\nfn f(inout a: float, b: float):\n\ta += b\n\nfn main():\n\tmut p = Point{x=1.0, y=2.0}\n\tf(&p.x, p.y + 1.0)\n\tprint(float_to_str(p.x))\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::MutableAliasingViolation),
        "expected E0032 MutableAliasingViolation; got {diags:?}"
    );
}

#[test]
fn inout_field_and_nested_read_of_other_root_ok() {
    // f(&p.x, q.y + 1.0) — the nested field read is of a DIFFERENT
    // root: no overlap, must not fire.
    let src = "struct Point:\n\tx: float\n\ty: float\n\nfn f(inout a: float, b: float):\n\ta += b\n\nfn main():\n\tmut p = Point{x=1.0, y=2.0}\n\tq = Point{x=3.0, y=4.0}\n\tf(&p.x, q.y + 1.0)\n\tprint(float_to_str(p.x))\n";
    let diags = check_src(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.code == DiagCode::MutableAliasingViolation),
        "no E0032 expected for different roots; got {diags:?}"
    );
}

#[test]
fn field_slice_projects_struct_root_field_reassign_rejected() {
    // v = p.name[0:1]; p.name = "xyz" — the reassign frees the old
    // field buffer the view points into (field_free_on_reassign), so
    // the P2 freeze must reject it: the slice projects the STRUCT's
    // storage, keyed on the struct root.
    let src = "struct Person:\n\tname: str\n\nfn main():\n\tmut p = Person{name=\"abc\"}\n\tv = p.name[0:1]\n\tp.name = \"xyz\"\n\tprint(v)\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::SourceProjected && d.message.contains("`p`")),
        "expected SourceProjected naming `p`; got {diags:?}"
    );
}

#[test]
fn field_slice_projects_struct_root_whole_struct_reassign_rejected() {
    // v = p.name[0:1]; p = Person{...} — the whole-struct reassign
    // drops the old struct (freeing the field buffer the view points
    // into); the Assign path's P2 freeze sees the projection now that
    // it registers on the struct root.
    let src = "struct Person:\n\tname: str\n\nfn main():\n\tmut p = Person{name=\"abc\"}\n\tv = p.name[0:1]\n\tp = Person{name=\"xyz\"}\n\tprint(v)\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::SourceProjected && d.message.contains("`p`")),
        "expected SourceProjected naming `p`; got {diags:?}"
    );
}

#[test]
fn copy_field_reassign_allowed_while_field_view_live() {
    // v = p.name[0:1]; p.age = 2 — a Copy-typed field reassign frees
    // nothing, so the freeze must not fire.
    let src = "struct Person:\n\tname: str\n\tage: int\n\nfn main():\n\tmut p = Person{name=\"abc\", age=1}\n\tv = p.name[0:1]\n\tp.age = 2\n\tprint(v)\n";
    let diags = check_src(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.severity == ryo_core::diag::Severity::Error),
        "no errors expected for a Copy-field reassign; got {diags:?}"
    );
    assert!(
        !diags.iter().any(|d| d.code == DiagCode::SourceProjected),
        "no SourceProjected expected for a Copy-field reassign; got {diags:?}"
    );
}

#[test]
fn field_slice_without_reassign_is_clean() {
    // v = p.name[0:1]; print(v) — a plain field slice registers the
    // projection on the struct root and defers the struct's drop past
    // the view's last use; no diagnostics.
    let src = "struct Person:\n\tname: str\n\nfn main():\n\tp = Person{name=\"abc\"}\n\tv = p.name[0:1]\n\tprint(v)\n";
    let diags = check_src(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.severity == ryo_core::diag::Severity::Error),
        "no errors expected; got: {diags:?}"
    );
}

#[test]
fn sibling_field_reassign_allowed_while_field_view_live() {
    // v = p.a[0:1]; p.b = "z" — the reassign frees field b's buffer,
    // which the view never pointed into: only the assigned field's own
    // buffer is threatened, so this must compile.
    let src = "struct P:\n\ta: str\n\tb: str\n\nfn main():\n\tmut p = P{a=\"x\", b=\"y\"}\n\tv = p.a[0:1]\n\tp.b = \"z\"\n\tprint(v)\n";
    let diags = check_src(src);
    assert!(
        !diags
            .iter()
            .any(|d| d.severity == ryo_core::diag::Severity::Error),
        "no errors expected for a sibling-field reassign; got {diags:?}"
    );
    assert!(
        !diags.iter().any(|d| d.code == DiagCode::SourceProjected),
        "sibling-field reassign must not trip the freeze; got {diags:?}"
    );
}

#[test]
fn same_field_reassign_rejected_while_field_view_live() {
    // v = p.a[0:1]; p.a = "z" — frees the very buffer v points into.
    let src = "struct P:\n\ta: str\n\tb: str\n\nfn main():\n\tmut p = P{a=\"x\", b=\"y\"}\n\tv = p.a[0:1]\n\tp.a = \"z\"\n\tprint(v)\n";
    let diags = check_src(src);
    assert!(
        diags
            .iter()
            .any(|d| d.code == DiagCode::SourceProjected && d.message.contains("`p`")),
        "expected SourceProjected naming `p`; got {diags:?}"
    );
}

#[test]
fn print_struct_then_use_again_no_move() {
    // M9.1: print() renders a struct via DebugRepr, which borrows the
    // operand root — the value must still be usable afterwards (a move
    // would make `q = p` a use-after-move).
    let src = "struct P:\n\tx: int\n\nfn main():\n\tp = P{x=1}\n\tprint(p)\n\tq = p\n\tprint(q)\n";
    let diags = check_src(src);
    assert!(
        diags.is_empty(),
        "print(struct) must borrow, not move; got {diags:?}"
    );
}

#[test]
fn print_needs_drop_struct_then_use_again_no_move() {
    // M9.1: the borrow proof only bites for needs-drop structs — `S`
    // holds a `str`, so the ownership pass tracks it and `t = s` is a
    // real move out of `s`: if print(s) moved s, this would be a
    // use-after-move (see the control test below).
    let src = "struct S:\n\tname: str\n\tx: int\n\nfn main():\n\ts = S{name=\"a\", x=1}\n\tprint(s)\n\tt = s\n\tprint(t)\n";
    let diags = check_src(src);
    assert!(
        diags.is_empty(),
        "print(struct) must borrow, not move; got {diags:?}"
    );
}

#[test]
fn print_needs_drop_struct_move_control() {
    // Negative control for the test above: an ACTUAL move of a
    // needs-drop struct followed by a use IS caught by the same
    // harness — so the clean run above proves the borrow, not harness
    // blindness.
    let src = "struct S:\n\tname: str\n\tx: int\n\nfn main():\n\ts = S{name=\"a\", x=1}\n\tt = s\n\tu = s\n";
    let diags = check_src(src);
    assert!(
        diags.iter().any(|d| d.code == DiagCode::UseAfterMove),
        "expected UseAfterMove for a real move-then-use; got {diags:?}"
    );
}
