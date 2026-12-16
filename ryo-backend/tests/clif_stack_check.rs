//! Object-symbol pins for the stack-limit check.
//! The CLIF text dump renders global-value symbols opaquely, so the
//! earliest pipeline stage where the callee name survives is the AOT
//! object's symbol table: every recursive call (a call-graph cycle
//! edge) is guarded by a check whose deferred cold block calls the
//! runtime's `ryo_stack_overflow` abort, so the emitted object must
//! contain that undefined symbol — and must not when no function is
//! recursive (non-recursive code carries no check at all).

use ryo_backend::codegen::Codegen;
use ryo_core::ownership::OwnershipSidecar;
use ryo_core::tir::Tir;
use target_lexicon::Triple;

fn analyze(
    src: &str,
) -> (
    Vec<Tir>,
    Vec<ryo_core::flow::Flow>,
    ryo_core::compilation::CompilationContext,
    OwnershipSidecar,
) {
    let mut context = ryo_core::compilation::CompilationContext::new();
    let source_id = context.register_source(std::path::PathBuf::from("test.ryo"), src.into());
    let (ast, parse_diags) = {
        let (source, pool) = context.source_and_pool_mut(source_id).expect("source");
        ryo_frontend::parse::parse_source(source, pool).expect("parse")
    };
    assert!(parse_diags.is_empty(), "parse should succeed");
    let mut astgen_sink = ryo_core::diag::DiagSink::new();
    let uir = ryo_frontend::astgen::generate(&ast, context.pool_mut(), &mut astgen_sink);
    let mut sema_sink = ryo_core::diag::DiagSink::new();
    let tirs = ryo_frontend::sema::analyze(
        &uir,
        &mut sema_sink,
        src,
        std::path::Path::new("test.ryo"),
        &mut context,
    );
    assert!(!sema_sink.has_errors(), "sema should succeed");
    let mut ownership_sink = ryo_core::diag::DiagSink::new();
    let flows: Vec<ryo_core::flow::Flow> = tirs
        .iter()
        .map(|t| ryo_core::flow::Flow::build(t, context.pool()))
        .collect();
    let sidecar =
        ryo_frontend::ownership::check(&tirs, &flows, context.pool(), &mut ownership_sink);
    assert!(!ownership_sink.has_errors(), "ownership should succeed");
    (tirs, flows, context, sidecar)
}

fn obj_bytes_of(src: &str) -> Vec<u8> {
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let mut codegen = Codegen::new_aot(Triple::host()).expect("AOT codegen should initialize");
    codegen
        .compile(&tirs, &flows, pool, &sidecar, false)
        .expect("compile should succeed");
    codegen.finish().expect("object emission should succeed")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn recursive_call_references_stack_overflow_abort() {
    // The self-call is a cycle edge: it is preceded by a load of
    // RYO_STACK_LIMIT and a branch to a cold block calling
    // ryo_stack_overflow. The data symbol reference does not survive
    // as a name at any earlier stage inspectable from here, so pin the
    // callee in the object symbol table instead (same pattern as
    // obj_bytes_dead_drop.rs).
    let obj = obj_bytes_of(
        "fn f(n: int) -> int:\n\tif n <= 0:\n\t\treturn 0\n\treturn f(n - 1) + 1\n\n\
         fn main():\n\tprint(f(1))\n",
    );
    assert!(
        contains(&obj, b"ryo_stack_overflow"),
        "recursive call must be guarded by the stack check"
    );
}

#[test]
fn mutual_recursion_references_stack_overflow_abort() {
    // Cycle edges are found per strongly connected component, so a
    // mutually recursive pair is guarded even without self-calls.
    let obj = obj_bytes_of(
        "fn even(n: int) -> bool:\n\tif n == 0:\n\t\treturn true\n\treturn odd(n - 1)\n\n\
         fn odd(n: int) -> bool:\n\tif n == 0:\n\t\treturn false\n\treturn even(n - 1)\n\n\
         fn main():\n\tprint(even(4))\n",
    );
    assert!(
        contains(&obj, b"ryo_stack_overflow"),
        "mutually recursive calls must be guarded by the stack check"
    );
}

#[test]
fn non_recursive_program_has_no_stack_check() {
    // No call-graph cycle, so no check and no reference to the abort.
    let obj = obj_bytes_of(
        "fn g(n: int) -> int:\n\treturn n * 2\n\n\
         fn f(n: int) -> int:\n\treturn g(n) + 1\n\n\
         fn main():\n\tprint(f(1))\n",
    );
    assert!(
        !contains(&obj, b"ryo_stack_overflow"),
        "non-recursive code must not carry the stack check"
    );
}
