use crate::output::write_stdout;
use ryo_core::diag::DiagSink;
use ryo_core::errors::CompilerError;
use ryo_frontend::{astgen, sema};
use std::path::Path;

use super::diagnostics::{fail_with_diags, finalize_diags, ownership_error_diag};
use super::emit::{
    display_ast, display_flow, display_tir, display_tokens, display_uir, generate_and_display_ir,
};
use super::options::{EmitKind, EmitSet};
use super::{compilation_from_source, read_source_file};

pub fn lex_command(file: &Path) -> Result<(), CompilerError> {
    let (context, source_id) = compilation_from_source(file, read_source_file(file)?)?;
    let source = context.sources().get(source_id)?;
    display_tokens(source, context.sources())
}

pub fn parse_command(file: &Path) -> Result<(), CompilerError> {
    let (mut context, source_id) = compilation_from_source(file, read_source_file(file)?)?;
    let parsed = {
        let (source, pool) = context.source_and_pool_mut(source_id)?;
        ryo_frontend::parse::parse_source(source, pool)
    };
    let (program, diags) = match parsed {
        Ok(v) => v,
        Err(diags) => return Err(fail_with_diags(diags, context.sources())),
    };
    display_ast(&program, context.pool())?;
    finalize_diags(diags, context.sources())?;
    Ok(())
}

/// Drive `ryo ir` with the requested set of IR sections.
///
/// `emit` is the user-supplied `--emit=<kind>[,<kind>...]` list.
/// Empty prints all five sections: AST, UIR, TIR, Flow, and CLIF.
///
/// Sections are normalized into pipeline order before printing
/// (AST → UIR → TIR → Flow → CLIF) so flag order is irrelevant. Stages
/// run only as far as the deepest requested section requires; an
/// `--emit=uir` invocation never reaches sema.
pub fn ir_command(file: &Path, emit: &[EmitKind]) -> Result<(), CompilerError> {
    let (mut context, source_id) = compilation_from_source(file, read_source_file(file)?)?;
    let (source_text, parsed) = {
        let (source, pool) = context.source_and_pool_mut(source_id)?;
        let source_text = source.text().to_owned();
        (source_text, ryo_frontend::parse::parse_source(source, pool))
    };

    let want = if emit.is_empty() {
        // Default: all five sections, in pipeline order. (Until
        // 2026-09 this was AST + CLIF only, a leftover from when
        // those were the only two dumps.)
        EmitSet {
            ast: true,
            uir: true,
            tir: true,
            flow: true,
            clif: true,
        }
    } else {
        EmitSet::from_args(emit)
    };
    let (program, parse_diags) = match parsed {
        Ok(v) => v,
        Err(diags) => return Err(fail_with_diags(diags, context.sources())),
    };

    if want.ast {
        display_ast(&program, context.pool())?;
        write_stdout(format_args!("\n"))?;
    }

    // Lex/parse diagnostics accumulate with the middle-end's so
    // a recovered syntax error never hides UIR/TIR-stage problems.
    let mut sink = DiagSink::new();
    for d in parse_diags {
        sink.emit(d);
    }

    // UIR / TIR / CLIF gating. We always *run* astgen if any of
    // those is asked for; sema only if TIR or CLIF; codegen only
    // if CLIF. Each stage's print is independent.
    let need_uir = want.uir || want.tir || want.flow || want.clif;
    if !need_uir {
        return finalize_diags(sink.into_diags(), context.sources());
    }

    let uir = astgen::generate(&program, context.pool_mut(), &mut sink);

    if want.uir {
        display_uir(&uir, context.pool())?;
        write_stdout(format_args!("\n"))?;
    }

    if !(want.tir || want.flow || want.clif) {
        // UIR-only run. Surface astgen diagnostics now, with a
        // non-zero exit if anything fired.
        return finalize_diags(sink.into_diags(), context.sources());
    }

    // For TIR / CLIF we also run sema. Per the §4.5 design, sema
    // returns a well-formed TIR even with errors (Unreachable
    // slots), and `--emit=tir` deliberately prints that partial
    // TIR — the whole point of the flag is debugging sema.
    let (tirs, sema_warnings) =
        sema::analyze_buffered(&uir, &mut sink, &source_text, file, &mut context);
    let analyzed = match ryo_frontend::pipeline::BuiltProgram::build(tirs, context.pool())
        .analyze(context.pool(), &mut sink)
    {
        Ok(analyzed) => analyzed,
        Err(error) => {
            sink.emit(ownership_error_diag(error));
            return Err(fail_with_diags(sink.into_diags(), context.sources()));
        }
    };
    let tirs = analyzed.tirs();
    let flows = analyzed.flows();
    let sidecar = analyzed.cleanup();
    // Sema warnings flush only after ownership has run: an ownership
    // error must suppress them exactly like a sema error would.
    if !sink.has_errors() {
        for d in sema_warnings {
            sink.emit(d);
        }
    }

    if want.tir {
        display_tir(tirs, context.pool())?;
        write_stdout(format_args!("\n"))?;
    }
    if want.flow {
        display_flow(tirs, flows, sidecar, context.pool())?;
    }

    if want.clif {
        // Codegen asserts no Unreachable instructions. If sema
        // failed, surface the diagnostics and abort — we cannot
        // produce a meaningful CLIF dump from a broken TIR.
        if sink.has_errors() {
            return finalize_diags(sink.into_diags(), context.sources());
        }
        let backend = analyzed
            .require_backend_transition(&context, context.pool())
            .map_err(CompilerError::CodegenError)?;
        generate_and_display_ir(
            backend.tirs(),
            backend.flows(),
            backend.pool(),
            backend.cleanup(),
        )?;
    }

    // Tail block: drains the sink whether sema/ownership were
    // clean or only emitted warnings. Without this `ryo ir` would
    // silently swallow W0001/W0002 on success.
    finalize_diags(sink.into_diags(), context.sources())
}
