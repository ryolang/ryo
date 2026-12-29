use super::super::*;

type CheckedSource = (
    Vec<Diag>,
    Result<OwnershipSidecar, OwnershipError>,
    Vec<ryo_core::tir::Tir>,
    Vec<ryo_core::flow::Flow>,
    ryo_core::compilation::CompilationContext,
);

/// Build an all-`Borrow` modes slice matching the length of an
/// argument list. The ownership pass reads `view.modes` directly,
/// so test/builtin call sites pass all-`Borrow` to avoid
/// accidentally moving arguments.
pub(super) fn all_borrow(args: &[TirRef]) -> Vec<ryo_core::tir::ParamMode> {
    vec![ryo_core::tir::ParamMode::Borrow; args.len()]
}

pub(super) fn test_declare(
    builder: &mut ryo_core::tir::TirBuilder,
    name: ryo_core::types::StringId,
    ty: ryo_core::types::TypeId,
    mutable: bool,
) -> ryo_core::tir::BindingId {
    builder.register_binding(ryo_core::tir::BindingInfo::new(
        name,
        ty,
        ryo_core::tir::BindingKind::Local {
            mutable,
            borrowed: false,
        },
        ryo_core::tir::ScopeId::from_index(0),
        ryo_core::span::Span::EMPTY,
    ))
}

pub(super) fn test_binding(
    builder: &mut ryo_core::tir::TirBuilder,
    name: ryo_core::types::StringId,
    ty: ryo_core::types::TypeId,
) -> ryo_core::tir::BindingId {
    if let Some((index, _)) = builder
        .bindings()
        .iter()
        .enumerate()
        .rev()
        .find(|(_, info)| info.name == name)
    {
        return ryo_core::tir::BindingId::from_index(index);
    }
    test_declare(builder, name, ty, false)
}

pub(super) fn test_var(
    builder: &mut ryo_core::tir::TirBuilder,
    name: ryo_core::types::StringId,
    ty: ryo_core::types::TypeId,
    span: ryo_core::span::Span,
) -> TirRef {
    let id = test_binding(builder, name, ty);
    builder.var(id, ty, span)
}

pub(super) fn test_var_decl(
    builder: &mut ryo_core::tir::TirBuilder,
    name: ryo_core::types::StringId,
    mutable: bool,
    ty: ryo_core::types::TypeId,
    initializer: TirRef,
    span: ryo_core::span::Span,
) -> TirRef {
    let id = test_declare(builder, name, ty, mutable);
    builder.var_decl(id, mutable, ty, initializer, span)
}

pub(super) fn test_assign(
    builder: &mut ryo_core::tir::TirBuilder,
    name: ryo_core::types::StringId,
    ty: ryo_core::types::TypeId,
    value: TirRef,
    span: ryo_core::span::Span,
) -> TirRef {
    let id = test_binding(builder, name, ty);
    builder.assign(id, ty, value, span)
}

pub(super) fn test_for_range(
    builder: &mut ryo_core::tir::TirBuilder,
    id: ryo_core::tir::BindingId,
    start: TirRef,
    end: TirRef,
    body: &[TirRef],
    ty: ryo_core::types::TypeId,
    span: ryo_core::span::Span,
) -> TirRef {
    builder.for_range(id, start, end, body, ty, span)
}

/// Take a function's artifact through its declaration identity.
pub(super) fn take_function_sidecar(
    sidecar: &mut OwnershipSidecar,
    decl: ryo_core::declaration::DeclId,
) -> FunctionSidecar {
    let entry = sidecar
        .function_mut(decl)
        .expect("function cleanup artifact");
    let name = entry.name;
    let arena_len = entry.free_on_reassign.len();
    std::mem::replace(entry, FunctionSidecar::new(name, arena_len))
}

/// Find payload drops that run when a match arm starts.
pub(super) fn block_start_drops(sidecar: &FunctionSidecar) -> Vec<&ryo_core::flow::DropOp> {
    sidecar
        .drops
        .iter()
        .filter(|d| matches!(d.position, ryo_core::flow::DropPosition::BlockStart { .. }))
        .collect()
}

/// Find drops that run before a block's terminator.
pub(super) fn pre_terminator_drops(sidecar: &FunctionSidecar) -> Vec<&ryo_core::flow::DropOp> {
    sidecar
        .drops
        .iter()
        .filter(|d| {
            matches!(
                d.position,
                ryo_core::flow::DropPosition::PreTerminator { .. }
            )
        })
        .collect()
}

/// Lex + parse + astgen + sema + ownership on a source snippet —
/// the full front-end, so the case-B tests read like the programs
/// users write. Returns every diagnostic from all four stages.
pub(super) fn check_src(input: &str) -> Vec<Diag> {
    check_src_full(input).0
}

/// `check_src` variant that also returns the ownership sidecar, the
/// TIRs, and the pool — for tests that pin Free anchors to specific
/// instructions.
pub(in crate::ownership) fn check_src_full(
    input: &str,
) -> (
    Vec<Diag>,
    OwnershipSidecar,
    Vec<ryo_core::tir::Tir>,
    ryo_core::compilation::CompilationContext,
) {
    let (diags, sidecar, tirs, _flows, context) = check_src_full_with_loop_budget(input, None);
    (
        diags,
        sidecar.expect("ownership analysis failed"),
        tirs,
        context,
    )
}

pub(in crate::ownership) fn check_src_full_with_flows(
    input: &str,
) -> (
    Vec<Diag>,
    OwnershipSidecar,
    Vec<ryo_core::tir::Tir>,
    Vec<ryo_core::flow::Flow>,
    ryo_core::compilation::CompilationContext,
) {
    let (diags, sidecar, tirs, flows, context) = check_src_full_with_loop_budget(input, None);
    (
        diags,
        sidecar.expect("ownership analysis failed"),
        tirs,
        flows,
        context,
    )
}

pub(super) fn try_check_src_with_loop_budget(
    input: &str,
    budget: usize,
) -> (Vec<Diag>, Result<OwnershipSidecar, OwnershipError>) {
    let (diags, sidecar, _tirs, _flows, _pool) =
        check_src_full_with_loop_budget(input, Some(LoopHeightCapOverride::Uniform(budget)));
    (diags, sidecar)
}

pub(super) fn try_check_src_with_loop_budget_sequence(
    input: &str,
    budgets: &[Option<usize>],
) -> (Vec<Diag>, Result<OwnershipSidecar, OwnershipError>) {
    let (diags, sidecar, _tirs, _flows, _pool) = check_src_full_with_loop_budget(
        input,
        Some(LoopHeightCapOverride::Sequence(
            budgets.iter().copied().collect(),
        )),
    );
    (diags, sidecar)
}

fn check_src_full_with_loop_budget(
    input: &str,
    loop_budget: Option<LoopHeightCapOverride>,
) -> CheckedSource {
    use crate::grammar::ParseState;
    use chumsky::Parser as _;
    use chumsky::input::Input as _;
    let mut pool = InternPool::new();
    let mut lex_sink = DiagSink::new();
    let tokens = crate::lexer::lex(input, &mut pool, &mut lex_sink);
    assert!(
        !lex_sink.has_errors(),
        "lex errors: {:?}",
        lex_sink.into_diags()
    );
    let token_stream = tokens[..].split_token_span(crate::lexer::eoi(
        ryo_core::source::SourceId::NONE,
        input.len(),
    ));
    let mut state = ParseState::new(pool);
    crate::grammar::program_parser()
        .parse_with_state(token_stream, &mut state)
        .into_result()
        .expect("parse ok");
    let (ast, mut pool) = state.into_parts();
    let mut sink = DiagSink::new();
    let uir = crate::astgen::generate(&ast, &mut pool, &mut sink);
    let mut context = ryo_core::compilation::CompilationContext::with_pool(pool);
    let (tirs, sema_warnings) = crate::sema::analyze_buffered(
        &uir,
        &mut sink,
        input,
        std::path::Path::new("<test>"),
        &mut context,
    );
    let flows: Vec<ryo_core::flow::Flow> = tirs
        .iter()
        .map(|t| ryo_core::flow::Flow::build(t, context.pool()))
        .collect();
    let sidecar = match loop_budget {
        Some(override_) => {
            try_check_with_loop_budget_override(&tirs, &flows, context.pool(), &mut sink, override_)
        }
        None => try_check(&tirs, &flows, context.pool(), &mut sink),
    };
    // Match the driver's deferred flush: sema warnings surface only
    // when the whole unit (including the ownership pass) is clean.
    if sidecar.is_ok() && !sink.has_errors() {
        for d in sema_warnings {
            sink.emit(d);
        }
    }
    (sink.into_diags(), sidecar, tirs, flows, context)
}

pub(super) fn w0003_count(diags: &[Diag]) -> usize {
    diags
        .iter()
        .filter(|d| d.code == DiagCode::RedundantMaterialize)
        .count()
}

pub(super) fn w0004_count(diags: &[Diag]) -> usize {
    diags
        .iter()
        .filter(|d| d.code == DiagCode::RedundantToBytes)
        .count()
}

/// Build the canonical Flow IR for a test's TIR — the same execution
/// structure the ownership pass and codegen share — for asserting
/// block membership of scheduled drops.
pub(super) fn build_flow(tir: &ryo_core::tir::Tir, pool: &InternPool) -> ryo_core::flow::Flow {
    ryo_core::flow::Flow::build(tir, pool)
}

/// The arm Flow IR blocks of the match at `m`, in wire (written) order —
/// the Switch arms of the match's terminator block.
pub(super) fn match_arm_blocks(
    flow: &ryo_core::flow::Flow,
    m: ryo_core::tir::TirRef,
) -> Vec<ryo_core::flow::BlockId> {
    let sw_block = flow.term_block_of(m).expect("match is a switch");
    let ryo_core::flow::Terminator::Switch { arms: rng, .. } = flow.term(sw_block) else {
        panic!("match is a switch")
    };
    rng.as_range()
        .map(|i| ryo_core::flow::BlockId(flow.extra[i]))
        .collect()
}
