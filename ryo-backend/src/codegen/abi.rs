//! One target-specific ABI description for declarations, calls, entry, and returns.

use super::{Codegen, cranelift_type_for, is_enum_type, is_fat_type, is_struct_type};
use cranelift::codegen::ir::{AbiParam, ArgumentPurpose, Signature, Type, types};
use cranelift::codegen::isa::CallConv;
use cranelift_module::Module;
use ryo_core::tir::{ParamMode, Tir};
use ryo_core::types::{InternPool, TypeId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValueAbi {
    Void,
    Scalar(Type),
    Fat,
    View,
    Struct,
    Enum,
}

impl ValueAbi {
    fn classify(ty: TypeId, pool: &InternPool, word: Type) -> Self {
        if ty == pool.void() {
            Self::Void
        } else if is_fat_type(ty, pool) {
            Self::Fat
        } else if pool.is_view(ty) {
            Self::View
        } else if is_struct_type(ty, pool) {
            Self::Struct
        } else if is_enum_type(ty, pool) {
            Self::Enum
        } else {
            Self::Scalar(cranelift_type_for(ty, pool, word))
        }
    }

    pub(super) fn indirect_return(self) -> bool {
        matches!(self, Self::Fat | Self::Struct | Self::Enum)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ParamAbi {
    pub ty: TypeId,
    pub mode: ParamMode,
    pub value: ValueAbi,
}

/// Immutable within one target module and its interned layout context.
#[derive(Clone, Debug)]
pub(super) struct LoweredAbi {
    pub target: target_lexicon::Triple,
    pub pointer_type: Type,
    pub layout_context: ryo_core::artifact::ArtifactId,
    pub signature: Signature,
    pub params: Vec<ParamAbi>,
    pub result: ValueAbi,
    pub result_type: TypeId,
    pub hosted_main: bool,
}

impl<M: Module> Codegen<M> {
    pub(super) fn lower_abi(&self, tir: &Tir, pool: &InternPool, is_main: bool) -> LoweredAbi {
        let params: Vec<_> = tir
            .params
            .iter()
            .map(|param| ParamAbi {
                ty: param.ty,
                mode: param.mode,
                value: ValueAbi::classify(param.ty, pool, self.int_type),
            })
            .collect();
        let result = ValueAbi::classify(tir.return_type, pool, self.int_type);
        let mut signature = self.module.make_signature();
        if !is_main && result.indirect_return() {
            signature.params.push(AbiParam::special(
                self.int_type,
                ArgumentPurpose::StructReturn,
            ));
        }
        for param in &params {
            if param.mode == ParamMode::Inout {
                signature.params.push(AbiParam::new(self.int_type));
                continue;
            }
            match param.value {
                ValueAbi::Fat => {
                    signature.params.push(AbiParam::new(self.int_type));
                    signature.params.push(AbiParam::new(types::I64));
                    signature.params.push(AbiParam::new(types::I64));
                }
                ValueAbi::View => {
                    signature.params.push(AbiParam::new(self.int_type));
                    signature.params.push(AbiParam::new(types::I64));
                }
                ValueAbi::Struct | ValueAbi::Enum => {
                    signature.params.push(AbiParam::new(self.int_type))
                }
                ValueAbi::Scalar(ty) => signature.params.push(AbiParam::new(ty)),
                ValueAbi::Void => {}
            }
        }
        if is_main {
            signature.params.push(AbiParam::new(self.int_type));
            signature
                .params
                .push(AbiParam::new(self.module.isa().pointer_type()));
            signature.returns.push(AbiParam::new(self.int_type));
        } else if let ValueAbi::Scalar(ty) = result {
            signature.returns.push(AbiParam::new(ty));
        }
        if !is_main && !result.indirect_return() && self.tail_candidates.contains(&tir.decl) {
            signature.call_conv = CallConv::Tail;
        }
        LoweredAbi {
            target: self.module.isa().triple().clone(),
            pointer_type: self.module.isa().pointer_type(),
            layout_context: pool.identity(),
            signature,
            params,
            result,
            result_type: tir.return_type,
            hosted_main: is_main,
        }
    }
}

#[cfg(test)]
thread_local! {
    static SAME_ABI_PAIR_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_same_abi_pair_visits() {
    SAME_ABI_PAIR_VISITS.with(|visits| visits.set(0));
}

#[cfg(test)]
fn same_abi_pair_visits() -> usize {
    SAME_ABI_PAIR_VISITS.with(|visits| visits.get())
}

pub(super) fn same_abi(pool: &InternPool, a: TypeId, b: TypeId) -> bool {
    use ryo_core::types::TypeKind;
    if a == b {
        return true;
    }
    let mut pending = vec![(a, b)];
    let mut visited = std::collections::HashSet::new();
    while let Some((a, b)) = pending.pop() {
        if a == b {
            continue;
        }
        if !visited.insert((a, b)) {
            continue;
        }
        #[cfg(test)]
        SAME_ABI_PAIR_VISITS.with(|visits| visits.set(visits.get() + 1));
        match (pool.kind(a), pool.kind(b)) {
            (
                TypeKind::DeclaredError | TypeKind::ErrorSet,
                TypeKind::DeclaredError | TypeKind::ErrorSet,
            ) => {
                if pool.error_set_view(a).members != pool.error_set_view(b).members {
                    return false;
                }
            }
            (TypeKind::ErrorUnion, TypeKind::ErrorUnion) => {
                let a = pool.error_union_view(a);
                let b = pool.error_union_view(b);
                pending.push((a.success, b.success));
                pending.push((a.error_set, b.error_set));
            }
            (TypeKind::AnonStruct, TypeKind::AnonStruct) => {
                let a = pool.struct_view(a);
                let b = pool.struct_view(b);
                if a.fields.len() != b.fields.len()
                    || a.fields
                        .iter()
                        .zip(&b.fields)
                        .any(|(a, b)| a.name != b.name)
                {
                    return false;
                }
                pending.extend(a.fields.iter().zip(&b.fields).map(|(a, b)| (a.ty, b.ty)));
            }
            _ => return false,
        }
    }
    true
}

impl LoweredAbi {
    pub(super) fn require_call(
        &self,
        pool: &InternPool,
        tir: &Tir,
        call: ryo_core::tir::TirRef,
    ) -> Result<(), String> {
        let view = tir.call_view(call);
        if view.args.len() != self.params.len()
            || view.modes.len() != self.params.len()
            || tir.inst(call).ty != self.result_type
        {
            return Err("call shape disagrees with the lowered callee ABI".into());
        }
        for ((arg, mode), param) in view.args.iter().zip(&view.modes).zip(&self.params) {
            if !same_abi(pool, tir.inst(arg).ty, param.ty) || mode != param.mode {
                return Err("call parameter disagrees with the lowered callee ABI".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ryo_core::declaration::DeclId;
    use ryo_core::types::{EnumVariantDef, VariantKind};

    #[test]
    fn deep_alias_struct_abi_uses_explicit_stack() {
        let mut pool = InternPool::new();
        let error_name = pool.intern_str("A");
        let member = pool.declare_error(DeclId::synthetic(0), error_name);
        pool.define_error(
            member,
            EnumVariantDef {
                name: error_name,
                kind: VariantKind::Unit,
                fields: Vec::new(),
            },
        );
        let family = pool.error_family(DeclId::synthetic(10), &[member]);
        let name = pool.intern_str("value");
        let mut a = family;
        let mut b = member;
        for _ in 0..10_000 {
            a = pool.anon_struct(&[(name, a)]);
            b = pool.anon_struct(&[(name, b)]);
        }

        assert!(same_abi(&pool, a, b));
    }

    #[test]
    fn equal_error_members_have_identical_layouts() {
        fn assert_layout(pool: &InternPool, a: TypeId, b: TypeId) {
            assert!(same_abi(pool, a, b));
            assert_eq!(pool.size_align(a), pool.size_align(b));
            let a_variants = pool.enum_view(a).variants().collect::<Vec<_>>();
            let b_variants = pool.enum_view(b).variants().collect::<Vec<_>>();
            assert_eq!(a_variants.len(), b_variants.len());
            for (a, b) in a_variants.iter().zip(&b_variants) {
                assert_eq!((a.name, a.kind, a.offset), (b.name, b.kind, b.offset));
                assert_eq!(a.fields.len(), b.fields.len());
                for (a, b) in a.fields.iter().zip(b.fields) {
                    assert_eq!(
                        (a.name, a.ty, a.offset, a.idx),
                        (b.name, b.ty, b.offset, b.idx)
                    );
                }
            }
        }

        let mut pool = InternPool::new();
        let unit_name = pool.intern_str("A");
        let unit = pool.declare_error(DeclId::synthetic(0), unit_name);
        pool.define_error(
            unit,
            EnumVariantDef {
                name: unit_name,
                kind: VariantKind::Unit,
                fields: vec![],
            },
        );
        let payload_name = pool.intern_str("B");
        let payload = pool.declare_error(DeclId::synthetic(1), payload_name);
        let field = pool.intern_str("0");
        pool.define_error(
            payload,
            EnumVariantDef {
                name: payload_name,
                kind: VariantKind::Tuple,
                fields: vec![(field, pool.str_())],
            },
        );
        let family = pool.error_family(DeclId::synthetic(10), &[unit, payload]);
        let structural = pool.error_set(&[unit, payload]);
        assert_layout(&pool, family, structural);

        let singleton = pool.error_family(DeclId::synthetic(11), &[unit]);
        assert_layout(&pool, singleton, unit);
        let payload_singleton = pool.error_family(DeclId::synthetic(12), &[payload]);
        assert_layout(&pool, payload_singleton, payload);
        assert_layout(&pool, payload, payload_singleton);
    }

    #[test]
    fn shared_alias_struct_abi_compares_each_pair_once() {
        reset_same_abi_pair_visits();
        let mut pool = InternPool::new();
        let error_name = pool.intern_str("A");
        let member = pool.declare_error(DeclId::synthetic(0), error_name);
        pool.define_error(
            member,
            EnumVariantDef {
                name: error_name,
                kind: VariantKind::Unit,
                fields: Vec::new(),
            },
        );
        let family = pool.error_family(DeclId::synthetic(10), &[member]);
        let name = pool.intern_str("value");
        let mut a = family;
        let mut b = member;
        for _ in 0..24 {
            a = pool.anon_struct(&[(name, a), (name, a)]);
            b = pool.anon_struct(&[(name, b), (name, b)]);
        }

        assert!(same_abi(&pool, a, b));
        assert_eq!(same_abi_pair_visits(), 25);
    }
}
