use crate::output::write_stdout;
use ryo_backend::codegen;
use ryo_core::errors::CompilerError;
use std::path::Path;

use super::diagnostics::fail_with_diags;
use super::emit::{display_ast, display_flow, display_tir, display_uir};
use super::lower_and_analyze;
use super::options::{EmitKind, EmitSet};
use super::{compilation_from_source, read_source_file};

/// JIT-compile and run `file`. The default output is exactly what
/// the compiled program writes to stdout/stderr — no compiler
/// banners — and the return value is the program's own exit code.
/// `--emit` additionally prints IR sections in pipeline order (AST
/// after parse; UIR/TIR after lowering; CLIF after codegen, before
/// execution), rendered identically to `ryo ir`. `program_args` are
/// forwarded to the program and published to the runtime's argv storage
/// by the entry shim before `main`'s first instruction; a synthetic
/// argv[0] — the source file path — is prepended so argc/argv match the
/// AOT binary's C-runtime table (argv[0] = invocation path, included
/// in the count). Callers with no program arguments pass `&[]`.
pub fn run_file(
    file: &Path,
    emit: &[EmitKind],
    program_args: &[String],
    show_inferred_errors: bool,
) -> Result<i32, CompilerError> {
    let (mut context, source_id) = compilation_from_source(file, read_source_file(file)?)?;
    let parsed = {
        let (source, pool) = context.source_and_pool_mut(source_id)?;
        ryo_frontend::parse::parse_source(source, pool)
    };
    let want = EmitSet::from_args(emit);
    let (program, parse_diags) = match parsed {
        Ok(v) => v,
        Err(diags) => return Err(fail_with_diags(diags, context.sources())),
    };

    if want.ast {
        display_ast(&program, context.pool())?;
        write_stdout(format_args!("\n"))?;
    }

    let (uir, analyzed) = lower_and_analyze(
        &program,
        &mut context,
        source_id,
        file,
        parse_diags,
        show_inferred_errors,
    )?;
    let backend = analyzed
        .require_backend_transition(&context, context.pool())
        .map_err(CompilerError::CodegenError)?;
    let tirs = backend.tirs();
    let flows = backend.flows();
    let sidecar = backend.cleanup();

    if want.uir {
        display_uir(&uir, backend.pool())?;
        write_stdout(format_args!("\n"))?;
    }
    if want.tir {
        display_tir(tirs, backend.pool())?;
        write_stdout(format_args!("\n"))?;
    }
    if want.flow {
        display_flow(tirs, flows, sidecar, backend.pool())?;
    }

    // Cranelift needs only the analyzed bodies and type pool, not the
    // source text or earlier representations retained by the front end.
    drop((program, uir));

    let mut codegen = codegen::Codegen::new_jit().map_err(CompilerError::CodegenError)?;
    let (main_id, clif) = codegen
        .compile(tirs, flows, backend.pool(), sidecar, want.clif)
        .map_err(CompilerError::CodegenError)?;
    if want.clif {
        write_stdout(format_args!("[Cranelift IR]\n"))?;
        write_stdout(format_args!("{clif}"))?;
    }

    drop(backend);
    drop((analyzed, context));
    let mut argv = Vec::with_capacity(program_args.len() + 1);
    argv.push(file.to_string_lossy().into_owned());
    argv.extend_from_slice(program_args);
    codegen
        .execute(main_id, &argv)
        .map_err(CompilerError::ExecutionError)
}
