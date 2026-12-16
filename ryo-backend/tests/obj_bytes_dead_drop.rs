//! Object-symbol pin for the M8.4.2 dead-drop free-family selection.
//! The CLIF text dump renders runtime callees opaquely
//! (`fn0 = u0:1 sig0`), so the earliest pipeline stage where the callee
//! name survives is the AOT object's symbol table: a conditional
//! dead-drop on a `bytes` owner must reference `ryo_bytes_free` and
//! never `ryo_str_free`.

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

fn object_bytes(src: &str) -> Vec<u8> {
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
fn bytes_conditional_dead_drop_references_bytes_free() {
    // A bytes owner conditionally reassigned and never read afterwards
    // yields a block-start dead drop (the ownership-side half is pinned
    // by `bytes_conditional_reassign_emits_dead_drop`), for which
    // codegen must select `ryo_bytes_free` (not `ryo_str_free`).
    //
    // Heap-backed byte producers require real destruction. An all-bytes
    // fixture also makes a string-family release an observable mismatch.
    let obj = object_bytes(
        "fn main():\n\tmut b = b\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\" + b\"!\"\n\tflag = false\n\tif flag:\n\t\tb = b\"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB\" + b\"?\"\n",
    );
    assert!(
        contains(&obj, b"ryo_bytes_free"),
        "dead-dropped bytes owner must reference ryo_bytes_free"
    );
    assert!(
        !contains(&obj, b"ryo_str_free"),
        "no str-family free may appear in an all-bytes dead-drop program"
    );
}
