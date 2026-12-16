//! CLIF-level checks for error-union construction and its enum-shaped ABI.

use ryo_backend::codegen::Codegen;
use ryo_core::ownership::OwnershipSidecar;
use ryo_core::tir::Tir;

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
    assert!(!astgen_sink.has_errors(), "astgen should succeed");
    let mut sema_sink = ryo_core::diag::DiagSink::new();
    let tirs = ryo_frontend::sema::analyze(
        &uir,
        &mut sema_sink,
        src,
        std::path::Path::new("test.ryo"),
        &mut context,
    );
    assert!(
        !sema_sink.has_errors(),
        "sema should succeed: {:?}",
        sema_sink.into_diags()
    );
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

fn clif_of(src: &str) -> String {
    let (tirs, flows, context, sidecar) = analyze(src);
    let pool = context.pool();
    let mut codegen = Codegen::new_jit().expect("JIT codegen should initialize");
    codegen
        .compile_and_dump_ir(&tirs, &flows, pool, &sidecar)
        .expect("codegen should succeed")
}

#[test]
fn error_return_uses_sret() {
    let clif = clif_of(
        "error NotFound\n\nfn fail() -> NotFound!int:\n\treturn NotFound\n\nfn main():\n\tresult = fail()\n\tprint(\"ok\\n\")\n",
    );
    assert!(
        clif.contains("sret"),
        "error-union return must use the hidden out-pointer ABI:\n{clif}"
    );
    assert!(
        clif.contains("explicit_slot"),
        "error-union values must use explicit enum-shaped slots:\n{clif}"
    );
}
