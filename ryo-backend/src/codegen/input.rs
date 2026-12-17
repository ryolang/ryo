//! Backend input preconditions.

use ryo_core::tir::{Tir, TirTag};

/// Reject typed bodies that still contain error placeholders.
pub(crate) fn no_unreachable_in(tirs: &[Tir]) -> bool {
    for tir in tirs {
        // Slot 0 is the reserved sentinel and intentionally has
        // tag = Unreachable in the builder; it is *never* part of a
        // body. Skip it.
        for inst in tir.instructions.iter().skip(1) {
            if matches!(inst.tag, TirTag::Unreachable) {
                return false;
            }
        }
    }
    true
}

fn call_payloads_decodable(tir: &Tir, pool: &ryo_core::types::InternPool) -> bool {
    tir.instructions
        .iter()
        .skip(1)
        .filter(|inst| inst.tag == TirTag::Call)
        .all(|inst| {
            let ryo_core::tir::TirData::Extra(range) = inst.data else {
                return false;
            };
            let Some(words) = tir.extra.get(range.as_range()) else {
                return false;
            };
            let Some(&argc) = words.get(3) else {
                return false;
            };
            let argc = argc as usize;
            let Some(expected_len) = argc
                .checked_mul(2)
                .and_then(|payload| payload.checked_add(4))
            else {
                return false;
            };
            if words.len() != expected_len {
                return false;
            }
            let name = ryo_core::types::StringId::from_raw(words[2]);
            if (name.raw() as usize) >= pool.string_count()
                || std::str::from_utf8(pool.bytes_payload(name)).is_err()
            {
                return false;
            }
            let (args, modes) = words[4..].split_at(argc);
            args.iter()
                .all(|arg| *arg != 0 && (*arg as usize) < tir.instructions.len())
                && modes.iter().all(|mode| *mode <= 2)
        })
}

fn require_call_payloads(tir: &Tir, pool: &ryo_core::types::InternPool) -> Result<(), String> {
    if call_payloads_decodable(tir, pool) {
        Ok(())
    } else {
        Err("malformed call payload".into())
    }
}

/// Release builds enforce association and supported transitions too.
pub(super) fn require_backend_input<'a>(
    tirs: &'a [Tir],
    flows: &'a [ryo_core::flow::Flow],
    sidecar: &'a ryo_core::ownership::OwnershipSidecar,
    pool: &'a ryo_core::types::InternPool,
) -> Result<CheckedInputs<'a>, String> {
    if tirs.len() != flows.len() {
        return Err("backend requires one Flow and cleanup artifact per body".into());
    }
    if !no_unreachable_in(tirs) {
        return Err("backend requires typed bodies without error placeholders".into());
    }
    let mut declarations = std::collections::HashSet::with_capacity(tirs.len());
    for (tir, flow) in tirs.iter().zip(flows) {
        if !declarations.insert(tir.decl) {
            return Err(format!("duplicate declaration identity for {:?}", tir.decl));
        }
        let cleanup = sidecar
            .function(tir.decl)
            .ok_or_else(|| format!("missing cleanup artifact for {:?}", tir.decl))?;
        tir.require_layout(pool)?;
        flow.require_layout(pool)?;
        tir.require_bindings()
            .map_err(|error| format!("backend binding validation: {error}"))?;
        if let Err(error) = flow.require_bindings(tir, pool) {
            // Rebuild only decodable bodies on this error path to expose lexical
            // scope violations; valid inputs pay no second Flow construction.
            let error = if call_payloads_decodable(tir, pool) {
                match ryo_core::flow::Flow::try_build(tir, pool) {
                    Err(scope_error) => scope_error,
                    Ok(_) => error,
                }
            } else {
                error
            };
            return Err(format!("backend binding validation: {error}"));
        }
        require_call_payloads(tir, pool)
            .map_err(|error| format!("backend binding validation: {error}"))?;
        for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
            if inst.tag != TirTag::Call {
                continue;
            }
            let r = ryo_core::tir::TirRef::from_raw(
                u32::try_from(index).expect("TIR instruction index exceeds u32"),
            );
            let call = tir.call_view(r);
            if let Some(callee) = call.callee
                && ryo_core::builtins::is_runtime_callee(call.name, pool)
            {
                return Err(format!(
                    "direct call to {callee:?} conflicts with backend runtime dispatch"
                ));
            }
        }
        cleanup.require_flow(tir, flow)?;
        if cleanup
            .validation
            .as_ref()
            .is_some_and(|result| !result.proof_complete())
        {
            return Err("backend rejects skipped or incomplete cleanup validation".into());
        }
    }
    if tirs.len() != sidecar.len() {
        return Err("backend requires one Flow and cleanup artifact per body".into());
    }
    Ok(CheckedInputs {
        tirs,
        flows,
        sidecar,
        pool,
    })
}

/// The checked references remain immutable throughout backend preparation.
pub(super) struct CheckedInputs<'a> {
    tirs: &'a [Tir],
    flows: &'a [ryo_core::flow::Flow],
    sidecar: &'a ryo_core::ownership::OwnershipSidecar,
    pool: &'a ryo_core::types::InternPool,
}

impl<'a> CheckedInputs<'a> {
    pub(super) fn prepare_body(&self, index: usize) -> Result<BackendReadyBody<'a>, String> {
        let tir = &self.tirs[index];
        let flow = &self.flows[index];
        let cleanup = self
            .sidecar
            .function(tir.decl)
            .ok_or_else(|| format!("missing cleanup artifact for {:?}", tir.decl))?;
        let plan = ryo_core::flow::cleanup::CleanupPlan::resolve(tir, flow, cleanup, self.pool)?;
        Ok(BackendReadyBody {
            tir,
            flow,
            cleanup,
            plan,
        })
    }
}

/// Only this validated representation can enter per-body Cranelift emission.
pub(super) struct BackendReadyBody<'a> {
    tir: &'a Tir,
    flow: &'a ryo_core::flow::Flow,
    cleanup: &'a ryo_core::ownership::FunctionSidecar,
    plan: ryo_core::flow::cleanup::CleanupPlan,
}

impl<'a> BackendReadyBody<'a> {
    pub(super) fn into_parts(
        self,
    ) -> (
        &'a Tir,
        &'a ryo_core::flow::Flow,
        &'a ryo_core::ownership::FunctionSidecar,
        ryo_core::flow::cleanup::CleanupPlan,
    ) {
        (self.tir, self.flow, self.cleanup, self.plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ryo_core::extra::ExtraRange;
    use ryo_core::tir::{ParamMode, TirBuilder, TirData};
    use ryo_core::types::InternPool;

    fn body_with_call(pool: &mut InternPool) -> (Tir, ExtraRange) {
        let span = ryo_core::span::Span::EMPTY;
        let mut builder = TirBuilder::new(pool.intern_str("main"), vec![], pool.void(), span)
            .with_layout_context(pool);
        let arg = builder.int_const(1, pool.int(), span);
        let call = builder.builtin_call(
            pool.intern_str("print"),
            &[arg],
            &[ParamMode::Borrow],
            pool.void(),
            span,
        );
        let statement = builder.unary(TirTag::ExprStmt, pool.void(), call, span);
        let end = builder.return_void(pool.void(), span);
        let tir = builder.finish(&[statement, end]);
        let range = match tir.inst(call).data {
            TirData::Extra(range) => range,
            _ => unreachable!("calls carry an extra range"),
        };
        (tir, range)
    }

    #[test]
    fn malformed_call_payloads_are_rejected() {
        type CorruptPayload = fn(&mut Tir, ExtraRange, &mut InternPool);
        let cases: [(&str, CorruptPayload); 4] = [
            ("wrong length", |tir, range, _| {
                tir.extra[range.offset as usize + 3] = 2;
            }),
            ("out-of-range name", |tir, range, pool| {
                tir.extra[range.offset as usize + 2] = pool.string_count() as u32;
            }),
            ("out-of-range argument", |tir, range, _| {
                tir.extra[range.offset as usize + 4] = u32::MAX;
            }),
            ("mode above 2", |tir, range, _| {
                tir.extra[range.offset as usize + 5] = 3;
            }),
        ];
        let mut pool = InternPool::new();
        for (name, corrupt) in cases {
            let (mut tir, range) = body_with_call(&mut pool);
            assert!(require_call_payloads(&tir, &pool).is_ok(), "{name}");
            corrupt(&mut tir, range, &mut pool);
            let error = require_call_payloads(&tir, &pool).expect_err(name);
            assert_eq!(error, "malformed call payload", "{name}");
        }
    }
}
