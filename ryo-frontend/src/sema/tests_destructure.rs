//! Destructuring-statement sema tests (M10): derived-coverage
//! suppression and arity messages that name the offending binding
//! instead of leaving the user counting. (The `(a) = x` recovery is
//! covered by parser tests plus an end-to-end test in
//! `ryo/tests/integration_destructuring.rs`.)

use super::tests::*;
use super::*;
use ryo_core::tir::TirTag;

#[test]
fn rename_typo_does_not_also_report_coverage() {
    // `{z = y} = {x=1}`: the unknown-field error is the mistake; the
    // coverage complaint is derived from it and must not fire too.
    let src = "fn main():\n\t{z = y} = {x=1}\n\tprint(y)\n";
    let (_t, diags, _p) = run_with_errors(src);
    assert_eq!(
        count_code(&diags, DiagCode::DestructureUnknownField),
        1,
        "expected exactly one E0114, got: {diags:?}"
    );
}

#[test]
fn arity_error_names_the_extra_binding() {
    // Too many positional bindings: the extras are named.
    let src = "fn main():\n\t(a, b, c) = (1, 2)\n\tprint(a)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let d = diags
        .iter()
        .find(|d| d.code == DiagCode::DestructureArity)
        .expect("E0113");
    assert!(
        d.message.contains("no field left to bind 'c'"),
        "got: {}",
        d.message
    );
}

#[test]
fn arity_error_names_the_exhausted_pun() {
    // A brace pun that runs out of fields: the pun is named.
    let src = "fn main():\n\t{a, b} = {a=1}\n\tprint(a)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let d = diags
        .iter()
        .find(|d| d.code == DiagCode::DestructureArity)
        .expect("E0113");
    assert!(
        d.message.contains("no field left to bind 'b'"),
        "got: {}",
        d.message
    );
}

#[test]
fn arity_error_names_the_uncovered_field() {
    // Too few bindings: the unbound shape fields are named.
    let src = "fn main():\n\t(a, b) = (1, 2, 3)\n\tprint(a)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let d = diags
        .iter()
        .find(|d| d.code == DiagCode::DestructureArity)
        .expect("E0113");
    assert!(
        d.message.contains("field '2' is not covered"),
        "got: {}",
        d.message
    );
}

#[test]
fn arity_error_never_leaks_compiler_temp_names() {
    // A nested element mints a `__ryo_destructure_N` temp; when the
    // pattern outruns the shape, the temp can land past the shape's
    // end. The message must count elements instead of naming the temp.
    let src = "fn main():\n\t(a, b, (c, d)) = (1, 2)\n\tprint(a)\n";
    let (_t, diags, _p) = run_with_errors(src);
    let d = diags
        .iter()
        .find(|d| d.code == DiagCode::DestructureArity)
        .expect("E0113");
    assert!(
        !d.message.contains("__ryo_destructure"),
        "arity message must not leak compiler temp names, got: {}",
        d.message
    );
    assert!(
        d.message
            .contains("1 extra pattern element has no field to bind"),
        "got: {}",
        d.message
    );
}

#[test]
fn named_recovery_uses_canonical_sequential_field_indices() {
    let src = "struct P:\n\tx: int\n\nfn main():\n\tp = P{x=1}\n\t{z = a} = p\n\tprint(a)\n";
    let (tirs, diags, context) = run_with_errors(src);
    let pool = context.pool();
    assert_eq!(count_code(&diags, DiagCode::DestructureUnknownField), 1);
    assert_eq!(diags.len(), 1, "diagnostics: {diags:?}");
    let main = tir_named(&tirs, pool, "main");
    let recovery = (1..main.instructions.len())
        .map(|index| TirRef::from_raw(index as u32))
        .rfind(|reference| main.inst(*reference).tag == TirTag::Destructure)
        .expect("recovery destructure");
    let view = main.destructure_view(recovery);
    assert_eq!(view.fields.len(), 1);
    assert_eq!(
        view.fields[0].field_index, 0,
        "raw StringId selector leaked"
    );
    let binding = view.fields[0].bind.expect("recovery binding");
    assert_eq!(main.destructure_bound_owner_refs(recovery).len(), 1);
    let flow = ryo_core::flow::Flow::build(main, pool);
    assert!(flow.resolve(binding).is_some(), "recovery token place");
}
