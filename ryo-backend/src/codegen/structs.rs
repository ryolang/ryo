//! Struct codegen (M9) — split from `expr.rs`/`mod.rs` to keep every
//! file under the 2000-line CI cap (`scripts/check_file_length.sh`).
//! Also home to the aggregate machinery every emitter shares: the
//! fat/struct type predicates, the slot-out runtime-call family, and
//! `build_signature`'s aggregate ABI.
//!
//! Memory-first model: every struct value lives in a stack slot of
//! `size`/`align` from `pool.struct_view`; `ValueRepr::Struct` carries
//! the slot address and struct-typed locals hold one address-bearing
//! `Variable` per binding (`struct_locals`). Field reads/writes,
//! copies, calls, and drops all go through that pointer. Copies are
//! FIELD-WISE, never byte-wise — a block copy would read uninitialized
//! padding bytes, which the ASan/Valgrind suites flag.

use cranelift::codegen::ir::{MemFlagsData, StackSlot, StackSlotData, StackSlotKind};
use cranelift::prelude::*;
use cranelift_module::{DataId, Module};
use ryo_core::tir::{BindingId, ParamMode, Tir, TirData, TirRef, TirTag};
use ryo_core::types::{InternPool, StringId, StructField, TypeId, TypeKind};

use super::enums::is_enum_type;
use super::expr::walker::{CodegenExprContext, EvalRequest};
use super::literals::store_string;
use super::{
    Codegen, CodegenNameIds, FunctionContext, STR_SLOT_SIZE, Terminator, ValueRepr,
    cranelift_type_for, ranges,
};

enum AggregateCopyTask {
    Struct {
        dst: Value,
        src: Value,
        ty: TypeId,
        deep: bool,
    },
    Enum {
        dst: Value,
        src: Value,
        ty: TypeId,
        deep: bool,
    },
    Variant {
        dst: Value,
        src: Value,
        block: Block,
        merge: Block,
        fields: Vec<StructField>,
        deep: bool,
    },
    FinishVariant {
        block: Block,
        merge: Block,
    },
    FinishEnum {
        merge: Block,
        otherwise: Block,
    },
}

impl<M: Module> Codegen<M> {
    /// Stack slot for a struct value of type `ty`, sized and aligned
    /// from the pool's layout (`StackSlotData`'s align is log2).
    pub(crate) fn struct_slot(
        builder: &mut FunctionBuilder,
        ctx: &FunctionContext<'_, M>,
        ty: TypeId,
    ) -> StackSlot {
        let view = ctx.pool.struct_view(ty);
        debug_assert!(view.align.is_power_of_two());
        builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            view.size,
            u8::try_from(view.align.trailing_zeros()).expect("struct align shift out of range"),
        ))
    }

    /// Materialize a struct-typed instruction, returning the address
    /// of its stack slot. Memoized into `inst_values` as
    /// `ValueRepr::Struct`.
    pub(crate) fn eval_inst_struct(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<Value, String> {
        match Self::eval_inst_with(
            builder,
            ctx,
            r,
            EvalRequest::Struct,
            CodegenExprContext::root(),
        )? {
            ValueRepr::Struct { addr } => Ok(addr),
            other => Err(format!(
                "eval_inst_struct: non-struct repr cached for %{}: {other:?}",
                r.index()
            )),
        }
    }

    pub(super) fn eval_inst_struct_d(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        context: CodegenExprContext,
    ) -> Result<Value, String> {
        if let Some(repr) = Self::cached_repr(ctx, r) {
            return match repr {
                ValueRepr::Struct { addr } => Ok(addr),
                _ => Err(format!(
                    "eval_inst_struct: non-struct repr cached for %{}",
                    r.index()
                )),
            };
        }
        let inst = ctx.tir.inst(r);
        if context.depth >= context.limit && Self::is_generic_expr_tag(inst.tag) {
            return match Self::eval_expr_machine(builder, ctx, r, EvalRequest::Struct)? {
                ValueRepr::Struct { addr } => Ok(addr),
                _ => unreachable!("struct request must produce a struct repr"),
            };
        }
        let addr = match inst.tag {
            TirTag::StructLit => Self::emit_struct_lit(builder, ctx, r, context)?,
            TirTag::Var => {
                let name = match inst.data {
                    TirData::Var(name) => name,
                    _ => unreachable!("Var must carry TirData::Var"),
                };
                let var = Self::read_slot(&ctx.struct_locals, name).ok_or_else(|| {
                    format!(
                        "Undefined struct variable: '{}'",
                        ctx.pool.str(ctx.tir.binding_name(name))
                    )
                })?;
                builder.use_var(var)
            }
            TirTag::FieldAccess => Self::field_addr_of_d(builder, ctx, r, context)?.0,
            TirTag::Match => {
                // M12: an aggregate-result match writes each value arm's
                // result into its pre-allocated result slot; the join
                // prologue cached the slot address as
                // `ValueRepr::Struct` when the Switch terminator was
                // dispatched.
                match Self::cached_repr(ctx, r) {
                    Some(ValueRepr::Struct { addr }) => addr,
                    other => {
                        return Err(format!(
                            "eval_inst_struct: match at %{} cached {other:?}, not a struct repr",
                            r.index()
                        ));
                    }
                }
            }
            TirTag::Call => {
                // Struct-returning call: emit_call handles sret and
                // caches ValueRepr::Struct for r.
                Self::emit_call_d(builder, ctx, r, context)?;
                match Self::cached_repr(ctx, r) {
                    Some(ValueRepr::Struct { addr }) => return Ok(addr),
                    _ => unreachable!("struct-returning call must cache ValueRepr::Struct"),
                }
            }
            other => {
                return Err(format!(
                    "eval_inst_struct: instruction at %{} is not a struct value (tag={other:?})",
                    r.index()
                ));
            }
        };
        Self::cache_repr(ctx, r, ValueRepr::Struct { addr });
        Ok(addr)
    }

    /// Address + field type of a `FieldAccess` chain: the base
    /// struct's slot address plus the field's byte offset.
    pub(crate) fn field_addr_of(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<(Value, TypeId), String> {
        Self::field_addr_of_d(builder, ctx, r, CodegenExprContext::root())
    }

    pub(super) fn field_addr_of_d(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        context: CodegenExprContext,
    ) -> Result<(Value, TypeId), String> {
        let inst = ctx.tir.inst(r);
        let TirData::FieldAccess {
            object,
            field_index,
        } = inst.data
        else {
            return Err(format!(
                "field_addr_of: instruction at %{} is not a FieldAccess",
                r.index()
            ));
        };
        let obj_ty = ctx.tir.inst(object).ty;
        let base = Self::eval_inst_struct_d(builder, ctx, object, context.child())?;
        let view = ctx.pool.struct_view(obj_ty);
        let field = view.fields[field_index as usize];
        let addr = if field.offset == 0 {
            base
        } else {
            builder.ins().iadd_imm_s(base, i64::from(field.offset))
        };
        Ok((addr, field.ty))
    }

    /// Address of an inout argument's pointee: a field path (`&p.x`)
    /// resolves through the FieldAccess chain, an enum value (M11) to
    /// its slot via the enum entry point, a whole struct to its slot.
    /// Passed directly to the callee, which mutates in place —
    /// no spill, no reload, no write-back entry.
    pub(super) fn inout_pointee_addr_d(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        context: CodegenExprContext,
    ) -> Result<Value, String> {
        if matches!(ctx.tir.inst(r).data, TirData::FieldAccess { .. }) {
            Ok(Self::field_addr_of_d(builder, ctx, r, context.child())?.0)
        } else if is_enum_type(ctx.tir.inst(r).ty, ctx.pool) {
            Self::eval_inst_enum_d(builder, ctx, r, context.child())
        } else {
            Self::eval_inst_struct_d(builder, ctx, r, context.child())
        }
    }

    /// Struct literal: fresh slot, then store each field at its offset.
    fn emit_struct_lit(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        context: CodegenExprContext,
    ) -> Result<Value, String> {
        let view = ctx.tir.struct_lit_view(r);
        let slot = Self::struct_slot(builder, ctx, view.ty);
        let addr = builder.ins().stack_addr(ctx.int_type, slot, 0);
        let sview = ctx.pool.struct_view(view.ty);
        for (field_index, value) in view.fields() {
            let field = sview.fields[field_index as usize];
            Self::store_field_value(builder, ctx, addr, field.offset, field.ty, value, context)?;
        }
        Ok(addr)
    }

    /// Store value `v` of type `field_ty` at `base + offset`. Scalars
    /// store directly; str/bytes store the (ptr, len, cap) triple;
    /// nested structs copy field-wise; nested enums copy tag + active
    /// payload; view fields are rejected by sema (Rule 6) and never
    /// reach here. Shared with enum payload stores (M11) — enum
    /// variant fields carry pool-absolute offsets, which the same
    /// `base + offset` addressing handles.
    pub(crate) fn store_field_value(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        base: Value,
        offset: u32,
        field_ty: TypeId,
        v: TirRef,
        context: CodegenExprContext,
    ) -> Result<(), String> {
        let off = i32::try_from(offset).expect("struct field offset exceeds i32");
        match ctx.pool.kind(field_ty) {
            TypeKind::Str | TypeKind::Bytes => {
                let repr =
                    Self::eval_inst_with(builder, ctx, v, EvalRequest::Fat, context.child())?;
                let (ptr, len, cap) = match repr {
                    ValueRepr::Str { ptr, len, cap } | ValueRepr::Bytes { ptr, len, cap } => {
                        (ptr, len, cap)
                    }
                    _ => unreachable!("str/bytes field value must produce a fat ValueRepr"),
                };
                builder.ins().store(MemFlagsData::trusted(), ptr, base, off);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), len, base, off + 8);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), cap, base, off + 16);
                Ok(())
            }
            TypeKind::View(_) => {
                Err("view struct field reached codegen; sema Rule 6 rejects it".to_string())
            }
            TypeKind::Struct | TypeKind::AnonStruct => {
                let ValueRepr::Struct { addr: src } =
                    Self::eval_inst_with(builder, ctx, v, EvalRequest::Struct, context.child())?
                else {
                    unreachable!("nested struct field must produce a struct repr")
                };
                let dst = if offset == 0 {
                    base
                } else {
                    builder.ins().iadd_imm_s(base, i64::from(offset))
                };
                Self::emit_struct_copy(builder, ctx, dst, src, field_ty)
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                let ValueRepr::Enum { addr: src } =
                    Self::eval_inst_with(builder, ctx, v, EvalRequest::Enum, context.child())?
                else {
                    unreachable!("nested enum field must produce an enum repr")
                };
                let dst = if offset == 0 {
                    base
                } else {
                    builder.ins().iadd_imm_s(base, i64::from(offset))
                };
                Self::emit_enum_copy(builder, ctx, dst, src, field_ty)
            }
            _ => {
                let ValueRepr::Scalar(val) =
                    Self::eval_inst_with(builder, ctx, v, EvalRequest::Scalar, context.child())?
                else {
                    unreachable!("scalar field value must produce a scalar repr")
                };
                builder.ins().store(MemFlagsData::trusted(), val, base, off);
                Ok(())
            }
        }
    }

    /// Scalar field read (M9): load the field's value from its
    /// computed address. Backs the `FieldAccess` arm of `eval_inst`.
    pub(super) fn eval_field_access_scalar_d(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        context: CodegenExprContext,
    ) -> Result<Value, String> {
        let (addr, field_ty) = Self::field_addr_of_d(builder, ctx, r, context.child())?;
        debug_assert!(
            !matches!(
                ctx.pool.kind(field_ty),
                TypeKind::Str
                    | TypeKind::Bytes
                    | TypeKind::View(_)
                    | TypeKind::Struct
                    | TypeKind::AnonStruct
            ),
            "non-scalar field reached the scalar FieldAccess path"
        );
        let cl_ty = cranelift_type_for(field_ty, ctx.pool, ctx.int_type);
        Ok(builder.ins().load(cl_ty, MemFlagsData::trusted(), addr, 0))
    }

    /// str/bytes field read (M9): load the (ptr, len, cap) triple from
    /// the field's address. Backs the `FieldAccess` arm of
    /// `eval_inst_fat`.
    pub(super) fn eval_field_access_fat_d(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        context: CodegenExprContext,
    ) -> Result<ValueRepr, String> {
        let (addr, field_ty) = Self::field_addr_of_d(builder, ctx, r, context.child())?;
        let ptr = builder
            .ins()
            .load(ctx.int_type, MemFlagsData::trusted(), addr, 0);
        let len = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), addr, 8);
        let cap = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), addr, 16);
        Ok(if matches!(ctx.pool.kind(field_ty), TypeKind::Bytes) {
            ValueRepr::Bytes { ptr, len, cap }
        } else {
            ValueRepr::Str { ptr, len, cap }
        })
    }

    pub(crate) fn emit_fat_deep_copy(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        field_addr: Value,
        ptr: Value,
        len: Value,
        cap: Value,
        field_ty: TypeId,
    ) -> Result<(Value, Value, Value), String> {
        let (ptr, len) =
            Self::emit_fat_bytes_ptr_len(builder, ctx, ptr, len, cap, Some(field_addr))?;
        let fn_name = if ctx.pool.kind(field_ty) == TypeKind::Bytes {
            "ryo_bytes_from_view"
        } else {
            "ryo_str_from_view"
        };
        Self::emit_slot_out_call(
            builder,
            ctx,
            fn_name,
            &[(ctx.int_type, ptr), (types::I64, len)],
            None,
        )
    }

    /// Field-wise struct copy (M9): NEVER a byte-wise block copy —
    /// reading uninitialized padding fails the ASan/Valgrind suites.
    /// Sizes and offsets are compile-time constants. The shared aggregate
    /// work list schedules each field and nested variant without recursion.
    pub(crate) fn emit_struct_copy(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        dst: Value,
        src: Value,
        ty: TypeId,
    ) -> Result<(), String> {
        Self::emit_struct_copy_impl(builder, ctx, dst, src, ty, false)
    }

    pub(crate) fn emit_struct_deep_copy(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        dst: Value,
        src: Value,
        ty: TypeId,
    ) -> Result<(), String> {
        Self::emit_struct_copy_impl(builder, ctx, dst, src, ty, true)
    }

    fn emit_struct_copy_impl(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        dst: Value,
        src: Value,
        ty: TypeId,
        deep: bool,
    ) -> Result<(), String> {
        Self::emit_aggregate_copy(builder, ctx, dst, src, ty, deep, false)
    }

    pub(super) fn emit_aggregate_copy(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        dst: Value,
        src: Value,
        ty: TypeId,
        deep: bool,
        is_enum: bool,
    ) -> Result<(), String> {
        let mut pending = vec![if is_enum {
            AggregateCopyTask::Enum { dst, src, ty, deep }
        } else {
            AggregateCopyTask::Struct { dst, src, ty, deep }
        }];
        while let Some(task) = pending.pop() {
            match task {
                AggregateCopyTask::Struct { dst, src, ty, deep } => {
                    let view = ctx.pool.struct_view(ty);
                    for field in view.fields.iter().rev() {
                        Self::schedule_aggregate_field(
                            builder,
                            ctx,
                            &mut pending,
                            dst,
                            src,
                            field,
                            deep,
                        )?;
                    }
                }
                AggregateCopyTask::Enum { dst, src, ty, deep } => {
                    if ctx.pool.enum_view(ty).is_empty() {
                        continue;
                    }
                    let tag = builder
                        .ins()
                        .load(types::I32, MemFlagsData::trusted(), src, 0);
                    builder.ins().store(MemFlagsData::trusted(), tag, dst, 0);
                    let variants: Vec<_> = ctx.pool.enum_view(ty).variants().collect();
                    let merge = builder.create_block();
                    let active: Vec<bool> = variants
                        .iter()
                        .map(|variant| !variant.fields.is_empty())
                        .collect();
                    let (cases, otherwise) = Self::emit_tag_dispatch_select(
                        builder,
                        variants.len(),
                        tag,
                        merge,
                        &active,
                    );
                    pending.push(AggregateCopyTask::FinishEnum { merge, otherwise });
                    for (block, variant) in cases.iter().zip(&variants).rev() {
                        pending.push(AggregateCopyTask::Variant {
                            dst,
                            src,
                            block: *block,
                            merge,
                            fields: variant.fields.to_vec(),
                            deep,
                        });
                    }
                }
                AggregateCopyTask::Variant {
                    dst,
                    src,
                    block,
                    merge,
                    fields,
                    deep,
                } => {
                    if block != merge {
                        builder.seal_block(block);
                        builder.switch_to_block(block);
                    }
                    pending.push(AggregateCopyTask::FinishVariant { block, merge });
                    for field in fields.iter().rev() {
                        Self::schedule_aggregate_field(
                            builder,
                            ctx,
                            &mut pending,
                            dst,
                            src,
                            field,
                            deep,
                        )?;
                    }
                }
                AggregateCopyTask::FinishVariant { block, merge } => {
                    if block != merge {
                        builder.ins().jump(merge, &[]);
                    }
                }
                AggregateCopyTask::FinishEnum { merge, otherwise } => {
                    builder.seal_block(otherwise);
                    builder.switch_to_block(otherwise);
                    super::enums::invalid_tag_trap(builder);
                    builder.seal_block(merge);
                    builder.switch_to_block(merge);
                }
            }
        }
        Ok(())
    }

    fn schedule_aggregate_field(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        pending: &mut Vec<AggregateCopyTask>,
        dst: Value,
        src: Value,
        field: &StructField,
        deep: bool,
    ) -> Result<(), String> {
        let kind = ctx.pool.kind(field.ty);
        if matches!(
            kind,
            TypeKind::Struct
                | TypeKind::AnonStruct
                | TypeKind::Enum
                | TypeKind::DeclaredError
                | TypeKind::ErrorSet
                | TypeKind::ErrorUnion
        ) {
            let s = if field.offset == 0 {
                src
            } else {
                builder.ins().iadd_imm_s(src, i64::from(field.offset))
            };
            let d = if field.offset == 0 {
                dst
            } else {
                builder.ins().iadd_imm_s(dst, i64::from(field.offset))
            };
            if matches!(kind, TypeKind::Struct | TypeKind::AnonStruct) {
                pending.push(AggregateCopyTask::Struct {
                    dst: d,
                    src: s,
                    ty: field.ty,
                    deep,
                });
            } else {
                pending.push(AggregateCopyTask::Enum {
                    dst: d,
                    src: s,
                    ty: field.ty,
                    deep,
                });
            }
            return Ok(());
        }
        Self::emit_field_copy_impl(builder, ctx, dst, src, field, deep)
    }

    /// Copy one field from `src` to `dst` (struct or enum bases,
    /// addressed by the field's pool-computed offset — absolute for
    /// enum variant fields, so both callers pass the aggregate base).
    /// str/bytes copy the fat triple; nested aggregates share an explicit
    /// work list, and scalars load+store (never bytes).
    fn emit_field_copy_impl(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        dst: Value,
        src: Value,
        field: &StructField,
        deep: bool,
    ) -> Result<(), String> {
        let off = i32::try_from(field.offset).expect("struct field offset exceeds i32");
        match ctx.pool.kind(field.ty) {
            TypeKind::Void => Ok(()),
            TypeKind::Str | TypeKind::Bytes => {
                let ptr = builder
                    .ins()
                    .load(ctx.int_type, MemFlagsData::trusted(), src, off);
                let len = builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), src, off + 8);
                let cap = builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), src, off + 16);
                let (ptr, len, cap) = if deep {
                    let field_addr = if field.offset == 0 {
                        src
                    } else {
                        builder.ins().iadd_imm_s(src, i64::from(field.offset))
                    };
                    Self::emit_fat_deep_copy(builder, ctx, field_addr, ptr, len, cap, field.ty)?
                } else {
                    (ptr, len, cap)
                };
                builder.ins().store(MemFlagsData::trusted(), ptr, dst, off);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), len, dst, off + 8);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), cap, dst, off + 16);
                Ok(())
            }
            TypeKind::View(_) => {
                Err("view struct field reached codegen; sema Rule 6 rejects it".to_string())
            }
            TypeKind::Struct | TypeKind::AnonStruct => {
                let s = if field.offset == 0 {
                    src
                } else {
                    builder.ins().iadd_imm_s(src, i64::from(field.offset))
                };
                let d = if field.offset == 0 {
                    dst
                } else {
                    builder.ins().iadd_imm_s(dst, i64::from(field.offset))
                };
                Self::emit_struct_copy_impl(builder, ctx, d, s, field.ty, deep)
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                let s = if field.offset == 0 {
                    src
                } else {
                    builder.ins().iadd_imm_s(src, i64::from(field.offset))
                };
                let d = if field.offset == 0 {
                    dst
                } else {
                    builder.ins().iadd_imm_s(dst, i64::from(field.offset))
                };
                if deep {
                    Self::emit_enum_deep_copy(builder, ctx, d, s, field.ty)
                } else {
                    Self::emit_enum_copy(builder, ctx, d, s, field.ty)
                }
            }
            _ => {
                let cl_ty = cranelift_type_for(field.ty, ctx.pool, ctx.int_type);
                let v = builder.ins().load(cl_ty, MemFlagsData::trusted(), src, off);
                builder.ins().store(MemFlagsData::trusted(), v, dst, off);
                Ok(())
            }
        }
    }

    /// Recursive field destruction (M9): for each needs-drop field,
    /// free str/bytes allocations via the existing runtime frees and
    /// recurse into nested structs. Copy fields are skipped.
    pub(crate) fn emit_struct_drop(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        addr: Value,
        ty: TypeId,
    ) -> Result<(), String> {
        let view = ctx.pool.struct_view(ty);
        for field in &view.fields {
            if !ctx.pool.needs_drop(field.ty) {
                continue;
            }
            Self::emit_field_drop(builder, ctx, addr, field.offset, field.ty)?;
        }
        Ok(())
    }

    /// Drop one needs-drop field at `base + offset`: str/bytes load
    /// (ptr, cap) and call the family free; a nested struct or enum
    /// recurses (whole-struct field destruction / tag-dispatched enum
    /// drop, M11). Shared with enum payload drops.
    pub(crate) fn emit_field_drop(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        base: Value,
        offset: u32,
        field_ty: TypeId,
    ) -> Result<(), String> {
        let off = i32::try_from(offset).expect("struct field offset exceeds i32");
        match ctx.pool.kind(field_ty) {
            TypeKind::Str | TypeKind::Bytes => {
                let ptr = builder
                    .ins()
                    .load(ctx.int_type, MemFlagsData::trusted(), base, off);
                let cap = builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), base, off + 16);
                let free_ref = if matches!(ctx.pool.kind(field_ty), TypeKind::Bytes) {
                    Self::declare_bytes_free(ctx, builder)?
                } else {
                    Self::declare_str_free(ctx, builder)?
                };
                builder.ins().call(free_ref, &[ptr, cap]);
                Ok(())
            }
            TypeKind::Struct | TypeKind::AnonStruct => {
                let addr = if offset == 0 {
                    base
                } else {
                    builder.ins().iadd_imm_s(base, i64::from(offset))
                };
                Self::emit_struct_drop(builder, ctx, addr, field_ty)
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                let addr = if offset == 0 {
                    base
                } else {
                    builder.ins().iadd_imm_s(base, i64::from(offset))
                };
                Self::emit_enum_drop(builder, ctx, addr, field_ty)
            }
            other => {
                unreachable!(
                    "needs_drop field of kind {other:?} is neither str/bytes nor aggregate"
                )
            }
        }
    }

    /// Lower a struct-typed call argument (M9): every mode passes an
    /// address. Borrow passes the existing slot address; Move/Copy
    /// transfer a field-wise copy in a fresh caller-side slot (the
    /// callee may mutate/free the contents per its mode).
    pub(super) fn emit_struct_call_arg_d(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        mode: ParamMode,
        context: CodegenExprContext,
    ) -> Result<Value, String> {
        let src = Self::eval_inst_struct_d(builder, ctx, r, context.child())?;
        if mode == ParamMode::Borrow {
            return Ok(src);
        }
        let ty = ctx.tir.inst(r).ty;
        let slot = Self::struct_slot(builder, ctx, ty);
        let dst = builder.ins().stack_addr(ctx.int_type, slot, 0);
        Self::emit_struct_copy(builder, ctx, dst, src, ty)?;
        Ok(dst)
    }

    /// `name = <struct value>`: bind `name` to the value's slot. A
    /// fresh producer (StructLit, struct-returning call) hands its
    /// slot over directly; any other source (a moved/copied Var, a
    /// nested-struct field read) is copied field-wise into a fresh
    /// slot so the binding owns storage independent of the source.
    pub(crate) fn emit_struct_var_decl(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<Terminator, String> {
        let inst = ctx.tir.inst(r);
        let view = ctx.tir.var_decl_view(r);
        let init_tag = ctx.tir.inst(view.initializer).tag;
        let addr = match init_tag {
            TirTag::StructLit | TirTag::Call => {
                Self::eval_inst_struct(builder, ctx, view.initializer)?
            }
            _ => {
                let src = Self::eval_inst_struct(builder, ctx, view.initializer)?;
                let slot = Self::struct_slot(builder, ctx, inst.ty);
                let dst = builder.ins().stack_addr(ctx.int_type, slot, 0);
                Self::emit_struct_copy(builder, ctx, dst, src, inst.ty)?;
                dst
            }
        };
        let var = builder.declare_var(ctx.int_type);
        builder.def_var(var, addr);
        Self::write_slot(
            &mut ctx.struct_locals,
            &mut ctx.struct_locals_undo,
            view.id,
            Some(var),
        );
        ctx.aggregate_binding_storage[view.id.index()] = Some(var);
        Ok(Terminator::None)
    }

    /// `name = <struct value>` on an existing binding: evaluate the
    /// RHS first (it may borrow the binding being overwritten), drop
    /// the old field values when the ownership pass scheduled it,
    /// then copy the new value field-wise into the existing slot.
    pub(crate) fn emit_struct_assign(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<Terminator, String> {
        let inst = ctx.tir.inst(r);
        let view = ctx.tir.assign_view(r);
        let name = view.id;
        let var = Self::read_slot(&ctx.struct_locals, name).ok_or_else(|| {
            format!(
                "Undefined struct variable in assign: '{}'",
                ctx.pool.str(ctx.tir.binding_name(name))
            )
        })?;
        let dst = builder.use_var(var);
        let src = Self::eval_inst_struct(builder, ctx, view.value)?;
        if ctx.sidecar.free_on_reassign[r.index()].is_some() {
            Self::emit_struct_drop(builder, ctx, dst, inst.ty)?;
        }
        Self::emit_struct_copy(builder, ctx, dst, src, inst.ty)?;
        Ok(Terminator::None)
    }

    /// Struct return (M9): sret — copy the value field-wise through
    /// the caller-provided out-pointer, then return no IR values.
    /// Mirrors the fat-return path (mod.rs Return arm).
    pub(crate) fn emit_struct_return(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
        operand: TirRef,
    ) -> Result<Terminator, String> {
        let sret = ctx
            .sret_ptr
            .expect("struct-returning fn must have sret_ptr");
        let src = Self::eval_inst_struct(builder, ctx, operand)?;
        let ret_ty = ctx.tir.return_type;
        Self::emit_struct_copy(builder, ctx, sret, src, ret_ty)?;
        Self::fire_payload(builder, ctx, r)?;
        Self::emit_return(builder, ctx, &[])?;
        Ok(Terminator::Return)
    }

    /// `path = value` (M9): compute the field address, evaluate the
    /// RHS first (it may borrow the very field being overwritten, e.g.
    /// `p.name = p.name + "x"`), drop the old field value when the
    /// ownership pass scheduled it (`field_free_on_reassign`), then
    /// store the new value as in a struct literal.
    pub(crate) fn emit_field_assign(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<Terminator, String> {
        let view = ctx.tir.field_assign_view(r);
        let (field_addr, field_ty) = Self::field_addr_of(builder, ctx, view.target)?;
        let drop_old = ctx.sidecar.field_free_on_reassign[r.index()].is_some();
        match ctx.pool.kind(field_ty) {
            TypeKind::Str | TypeKind::Bytes => {
                let repr = Self::eval_inst_fat(builder, ctx, view.value)?;
                let (ptr, len, cap) = match repr {
                    ValueRepr::Str { ptr, len, cap } | ValueRepr::Bytes { ptr, len, cap } => {
                        (ptr, len, cap)
                    }
                    _ => unreachable!("str/bytes field value must produce a fat ValueRepr"),
                };
                if drop_old {
                    Self::emit_field_drop(builder, ctx, field_addr, 0, field_ty)?;
                }
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), ptr, field_addr, 0);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), len, field_addr, 8);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), cap, field_addr, 16);
            }
            TypeKind::View(_) => {
                return Err("view struct field reached codegen; sema Rule 6 rejects it".to_string());
            }
            TypeKind::Struct | TypeKind::AnonStruct => {
                let src = Self::eval_inst_struct(builder, ctx, view.value)?;
                if drop_old {
                    Self::emit_field_drop(builder, ctx, field_addr, 0, field_ty)?;
                }
                Self::emit_struct_copy(builder, ctx, field_addr, src, field_ty)?;
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                let src = Self::eval_inst_enum(builder, ctx, view.value)?;
                if drop_old {
                    Self::emit_field_drop(builder, ctx, field_addr, 0, field_ty)?;
                }
                Self::emit_enum_copy(builder, ctx, field_addr, src, field_ty)?;
            }
            _ => {
                debug_assert!(
                    !drop_old,
                    "field_free_on_reassign on a Copy field is an ownership-pass bug"
                );
                let val = Self::eval_inst(builder, ctx, view.value)?;
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), val, field_addr, 0);
            }
        }
        Ok(Terminator::None)
    }

    /// `path op= value` (M9): load the field, apply the checked
    /// operator (same spec §18 rules as bare CompoundAssign, minus the
    /// range facts — fields have no binding facts), store it back.
    /// Sema restricts compound field assignment to int/float fields,
    /// so no old-value free applies.
    pub(crate) fn emit_compound_field_assign(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<Terminator, String> {
        let view = ctx.tir.compound_field_assign_view(r);
        debug_assert!(ctx.sidecar.field_free_on_reassign[r.index()].is_none());
        let (field_addr, field_ty) = Self::field_addr_of(builder, ctx, view.target)?;
        let rhs = Self::eval_inst(builder, ctx, view.value)?;
        let cl_ty = cranelift_type_for(field_ty, ctx.pool, ctx.int_type);
        let current = builder
            .ins()
            .load(cl_ty, MemFlagsData::trusted(), field_addr, 0);
        let is_float = field_ty == ctx.pool.float();
        let rhs_range = ranges::int_range_of(ctx.tir, &ctx.range_facts, view.value);
        let result = Self::emit_compound_op(
            builder, ctx, view.op, is_float, None, rhs_range, current, rhs,
        )?;
        builder
            .ins()
            .store(MemFlagsData::trusted(), result, field_addr, 0);
        Ok(Terminator::None)
    }

    /// Whole-struct scheduled Free (M9): when `target` is struct-typed,
    /// resolve its slot address — the binding's CURRENT `struct_locals`
    /// entry (same reasoning as the fat `free_binding_ids` path) or
    /// the producing inst's cached `ValueRepr::Struct` — and run the
    /// recursive field drop. Returns `Ok(true)` when the target was a
    /// struct (handled), so the caller skips the fat path.
    pub(crate) fn try_emit_struct_free(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        target: TirRef,
        binding: Option<BindingId>,
    ) -> Result<bool, String> {
        let ty = if let Some(idx) = target.as_param_index() {
            ctx.tir.params[idx as usize].ty
        } else {
            ctx.tir.inst(target).ty
        };
        if !matches!(ctx.pool.kind(ty), TypeKind::Struct | TypeKind::AnonStruct) {
            return Ok(false);
        }
        let addr = if let Some(binding) = binding {
            let var = Self::read_slot(&ctx.aggregate_binding_storage, binding)
                .ok_or_else(|| format!("aggregate release has no storage for {binding:?}"))?;
            builder.use_var(var)
        } else {
            match Self::cached_repr(ctx, target) {
                Some(ValueRepr::Struct { addr }) => addr,
                _ => {
                    return Err(format!(
                        "aggregate release has no value storage for {target:?}"
                    ));
                }
            }
        };
        Self::emit_struct_drop(builder, ctx, addr, ty)?;
        Ok(true)
    }

    /// Memberwise struct equality (M9.1): one `emit_field_eq` per field
    /// pair in declaration order, AND-reduced with `band` — equality
    /// has no side effects, so a branchless chain beats short-circuit
    /// branching. `negate` flips the final i8 for `!=`. Both operands
    /// are borrowed, never consumed. Enum payload equality (M11)
    /// reuses `emit_field_eq` per active-variant field.
    pub(crate) fn emit_struct_eq(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        lhs_addr: Value,
        rhs_addr: Value,
        ty: TypeId,
        negate: bool,
    ) -> Result<Value, String> {
        let view = ctx.pool.struct_view(ty);
        let mut acc: Option<Value> = None;
        for field in &view.fields {
            let lhs_field = if field.offset == 0 {
                lhs_addr
            } else {
                builder.ins().iadd_imm_s(lhs_addr, i64::from(field.offset))
            };
            let rhs_field = if field.offset == 0 {
                rhs_addr
            } else {
                builder.ins().iadd_imm_s(rhs_addr, i64::from(field.offset))
            };
            let field_eq = Self::emit_field_eq(builder, ctx, lhs_field, rhs_field, field)?;
            acc = Some(match acc {
                None => field_eq,
                Some(prev) => builder.ins().band(prev, field_eq),
            });
        }
        let result = match acc {
            Some(v) => v,
            // A fieldless struct equals itself.
            None => builder.ins().iconst(types::I8, 1),
        };
        // `band` yields i8 0/1 (1 = all fields equal). `!=` is the
        // boolean NOT of that — for a 0/1 value, `result == 0`.
        if negate {
            let zero = builder.ins().iconst(types::I8, 0);
            Ok(builder.ins().icmp(IntCC::Equal, result, zero))
        } else {
            Ok(result)
        }
    }

    /// Compare one field pair at the given already-offset addresses:
    /// int/bool fields `icmp eq` on the loaded values, float fields
    /// `fcmp eq` (IEEE, no fast-math: a NaN field makes the aggregate
    /// never equal itself), str/bytes fields the runtime content
    /// compare on both extracted `(ptr, len)` pairs, nested structs
    /// and enums (M11) recurse. Shared by struct memberwise equality
    /// and enum per-variant payload equality.
    pub(crate) fn emit_field_eq(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        lhs_field: Value,
        rhs_field: Value,
        field: &StructField,
    ) -> Result<Value, String> {
        let field_kind = ctx.pool.kind(field.ty);
        match field_kind {
            TypeKind::Int | TypeKind::Bool => {
                let cl_ty = cranelift_type_for(field.ty, ctx.pool, ctx.int_type);
                let lv = builder
                    .ins()
                    .load(cl_ty, MemFlagsData::trusted(), lhs_field, 0);
                let rv = builder
                    .ins()
                    .load(cl_ty, MemFlagsData::trusted(), rhs_field, 0);
                Ok(builder.ins().icmp(IntCC::Equal, lv, rv))
            }
            TypeKind::Float => {
                let lv = builder
                    .ins()
                    .load(types::F64, MemFlagsData::trusted(), lhs_field, 0);
                let rv = builder
                    .ins()
                    .load(types::F64, MemFlagsData::trusted(), rhs_field, 0);
                Ok(builder.ins().fcmp(FloatCC::Equal, lv, rv))
            }
            k @ (TypeKind::Str | TypeKind::Bytes) => {
                let is_bytes = matches!(k, TypeKind::Bytes);
                let (lp, ll, lc) = Self::emit_debug_field_triple(builder, ctx, lhs_field);
                let (rp, rl, rc) = Self::emit_debug_field_triple(builder, ctx, rhs_field);
                // Inline (SSO) fields keep their bytes in the struct
                // slot: extract against the slot address as the
                // inline home, exactly like the repr path.
                let (lvp, lvl) =
                    Self::emit_fat_bytes_ptr_len(builder, ctx, lp, ll, lc, Some(lhs_field))?;
                let (rvp, rvl) =
                    Self::emit_fat_bytes_ptr_len(builder, ctx, rp, rl, rc, Some(rhs_field))?;
                let fn_name = if is_bytes {
                    "ryo_bytes_eq"
                } else {
                    "ryo_str_eq"
                };
                let eq_ref = Self::declare_runtime_fn(
                    ctx,
                    builder,
                    fn_name,
                    &[ctx.int_type, types::I64, ctx.int_type, types::I64],
                    &[types::I8],
                )?;
                let call = builder.ins().call(eq_ref, &[lvp, lvl, rvp, rvl]);
                Ok(builder.inst_results(call)[0])
            }
            // Nested nominal or anonymous (M10) shapes and enums (M11)
            // both recurse: `struct_view` reads either struct payload,
            // and `emit_enum_eq` dispatches on the discriminant.
            TypeKind::Struct | TypeKind::AnonStruct => {
                Self::emit_struct_eq(builder, ctx, lhs_field, rhs_field, field.ty, false)
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                Self::emit_enum_eq(builder, ctx, lhs_field, rhs_field, field.ty, false)
            }
            TypeKind::View(_) => {
                Err("view struct field reached codegen; sema Rule 6 rejects it".to_string())
            }
            other => Err(format!(
                "emit_field_eq: field '{}' has non-comparable type kind {other:?}",
                ctx.pool.str(field.name),
            )),
        }
    }

    /// Debug representation of the struct value at `addr` (M9.1):
    /// builds `Name{f=v, f=v}` in declaration order, no spaces, into a
    /// fresh `RyoStrFat` slot whose address is returned. The string is
    /// assembled in place with an `__ryo_str_push` chain: the result
    /// slot is seeded with the runtime's canonical empty value
    /// (`{null, 0, 0}` — what `ryo_str_concat` writes for two empty
    /// halves; the push ABI never reads the ptr at len 0), then
    /// punctuation and field names come from read-only .rodata while
    /// each field value renders into a temp slot, is pushed, and is
    /// freed immediately (the push copies the bytes first, and
    /// `ryo_str_free` is a runtime no-op for inline/static caps).
    /// str fields are quoted and borrowed straight out of the struct —
    /// the struct keeps owning them, so no free fires. Anonymous
    /// structs (M10) render with no name prefix, and an anon shape
    /// whose fields are exactly `"0"`, `"1"`, … `"n-1"` in written
    /// order — the tuple spelling — renders in paren form instead:
    /// `(v0, v1)`, single field `(v,)`; any other anon shape renders
    /// braces with names (`{0=1, x=2}`). Nested structs recurse; the
    /// nested repr temp frees after its push into the enclosing
    /// result.
    pub(crate) fn emit_debug_repr(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        addr: Value,
        ty: TypeId,
    ) -> Result<Value, String> {
        let view = ctx.pool.struct_view(ty);
        // Anon structs intern the "" sentinel as their name.
        let anon = ctx.pool.str(view.name).is_empty();
        // Tuple-sugar paren form: same predicate as the pool's type
        // display — every field name is its index in decimal. Mixed
        // shapes (`{0=1, x=2}`) fall through to braces.
        let paren_form = anon
            && view
                .fields
                .iter()
                .enumerate()
                .all(|(i, field)| ctx.pool.str(field.name).parse::<usize>() == Ok(i));
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            STR_SLOT_SIZE,
            3,
        ));
        let result = builder.ins().stack_addr(ctx.int_type, slot, 0);
        let zero = builder.ins().iconst(ctx.int_type, 0);
        let zero64 = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .store(MemFlagsData::trusted(), zero, result, 0);
        builder
            .ins()
            .store(MemFlagsData::trusted(), zero64, result, 8);
        builder
            .ins()
            .store(MemFlagsData::trusted(), zero64, result, 16);

        if !anon {
            Self::push_debug_name(builder, ctx, result, view.name)?;
        }
        Self::push_debug_static(builder, ctx, result, if paren_form { "(" } else { "{" })?;
        for (i, field) in view.fields.iter().enumerate() {
            if i > 0 {
                Self::push_debug_static(builder, ctx, result, ", ")?;
            }
            if !paren_form {
                Self::push_debug_name(builder, ctx, result, field.name)?;
                Self::push_debug_static(builder, ctx, result, "=")?;
            }
            let field_addr = if field.offset == 0 {
                addr
            } else {
                builder.ins().iadd_imm_s(addr, i64::from(field.offset))
            };
            Self::emit_debug_field_value(builder, ctx, result, field_addr, field.ty)
                .map_err(|e| format!("emit_debug_repr: {e}"))?;
        }
        // A single-field paren form needs the trailing comma: `(v,)`.
        if paren_form && view.fields.len() == 1 {
            Self::push_debug_static(builder, ctx, result, ",")?;
        }
        Self::push_debug_static(builder, ctx, result, if paren_form { ")" } else { "}" })?;
        Ok(result)
    }

    /// Render one aggregate field's Debug value at its (already
    /// addressed) slot address and push it onto `result` — the value
    /// half of `emit_debug_repr`'s field loop, shared with enum
    /// payload rendering (M11). str fields are quoted and borrowed
    /// straight out of the aggregate (which keeps owning the field);
    /// nested structs recurse through `emit_debug_repr`; nested enums
    /// through `eval_enum_debug_repr`; rendered temps free after their
    /// push (a no-op when the render stayed inline).
    pub(crate) fn emit_debug_field_value(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        result: Value,
        field_addr: Value,
        field_ty: TypeId,
    ) -> Result<(), String> {
        match ctx.pool.kind(field_ty) {
            TypeKind::Int | TypeKind::Float | TypeKind::Bool => {
                let cl_ty = cranelift_type_for(field_ty, ctx.pool, ctx.int_type);
                let v = builder
                    .ins()
                    .load(cl_ty, MemFlagsData::trusted(), field_addr, 0);
                let (fn_name, param_ty) = match ctx.pool.kind(field_ty) {
                    TypeKind::Int => ("ryo_int_to_str", ctx.int_type),
                    TypeKind::Float => ("ryo_float_to_str", types::F64),
                    _ => ("ryo_bool_to_str", types::I8),
                };
                let (tmp_addr, p, l, c) =
                    Self::emit_debug_render(builder, ctx, fn_name, &[(param_ty, v)])?;
                Self::emit_debug_push_result(builder, ctx, result, tmp_addr, p, l, c)
            }
            TypeKind::Str => {
                // Borrowed straight out of the aggregate (which keeps
                // owning the field), raw (unescaped) content,
                // quoted — named and anonymous structs alike
                // (M10: the anon repr matches named structs and
                // Python container repr).
                let (p, l, c) = Self::emit_debug_field_triple(builder, ctx, field_addr);
                let (vp, vl) =
                    Self::emit_fat_bytes_ptr_len(builder, ctx, p, l, c, Some(field_addr))?;
                Self::push_debug_static(builder, ctx, result, "\"")?;
                Self::emit_debug_push(builder, ctx, result, vp, vl)?;
                Self::push_debug_static(builder, ctx, result, "\"")
            }
            TypeKind::Bytes => {
                let (p, l, c) = Self::emit_debug_field_triple(builder, ctx, field_addr);
                let (vp, vl) =
                    Self::emit_fat_bytes_ptr_len(builder, ctx, p, l, c, Some(field_addr))?;
                let (tmp_addr, p, l, c) = Self::emit_debug_render(
                    builder,
                    ctx,
                    "__ryo_bytes_repr",
                    &[(ctx.int_type, vp), (types::I64, vl)],
                )?;
                Self::emit_debug_push_result(builder, ctx, result, tmp_addr, p, l, c)
            }
            TypeKind::Struct | TypeKind::AnonStruct => {
                let nested = Self::emit_debug_repr(builder, ctx, field_addr, field_ty)?;
                let (p, l, c) = Self::emit_debug_field_triple(builder, ctx, nested);
                let (vp, vl) = Self::emit_fat_bytes_ptr_len(builder, ctx, p, l, c, Some(nested))?;
                Self::emit_debug_push(builder, ctx, result, vp, vl)?;
                // The nested repr temp is fully copied into the
                // enclosing result — release it (a no-op when the
                // nested render stayed inline).
                let free_ref = Self::declare_str_free(ctx, builder)?;
                builder.ins().call(free_ref, &[p, c]);
                Ok(())
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                let nested = Self::eval_enum_debug_repr(builder, ctx, field_addr, field_ty)?;
                let (p, l, c) = Self::emit_debug_field_triple(builder, ctx, nested);
                let (vp, vl) = Self::emit_fat_bytes_ptr_len(builder, ctx, p, l, c, Some(nested))?;
                Self::emit_debug_push(builder, ctx, result, vp, vl)?;
                let free_ref = Self::declare_str_free(ctx, builder)?;
                builder.ins().call(free_ref, &[p, c]);
                Ok(())
            }
            TypeKind::View(_) => {
                Err("view struct field reached codegen; sema Rule 6 rejects it".to_string())
            }
            other => Err(format!("field has non-renderable type kind {other:?}",)),
        }
    }

    /// Load the (ptr, len, cap) triple stored at a struct field's
    /// address (or a finished repr slot). Inline values keep their
    /// bytes and tag in the slot itself; the loaded ptr/len words are
    /// only meaningful for heap/static values, so consumers route the
    /// triple through `emit_fat_bytes_ptr_len` with the slot address
    /// as the inline home.
    fn emit_debug_field_triple(
        builder: &mut FunctionBuilder,
        ctx: &FunctionContext<'_, M>,
        field_addr: Value,
    ) -> (Value, Value, Value) {
        let ptr = builder
            .ins()
            .load(ctx.int_type, MemFlagsData::trusted(), field_addr, 0);
        let len = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), field_addr, 8);
        let cap = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), field_addr, 16);
        (ptr, len, cap)
    }

    /// Run one slot-out repr producer (`ryo_*_to_str`, `__ryo_bytes_repr`)
    /// into a fresh temp slot. Returns the temp's slot address plus its
    /// loaded triple — the caller pushes the bytes (extracted against
    /// the slot address: inline renders keep their bytes in the slot)
    /// and then frees the temp.
    fn emit_debug_render(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        fn_name: &'static str,
        args: &[(types::Type, Value)],
    ) -> Result<(Value, Value, Value, Value), String> {
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            STR_SLOT_SIZE,
            3,
        ));
        let tmp_addr = builder.ins().stack_addr(ctx.int_type, slot, 0);
        let (p, l, c) = Self::emit_slot_out_call(builder, ctx, fn_name, args, Some(slot))?;
        Ok((tmp_addr, p, l, c))
    }

    /// Push a freshly rendered temp's bytes onto the repr and free the
    /// temp. The push copies the bytes out of the temp first;
    /// `ryo_str_free` no-ops on inline/static caps.
    fn emit_debug_push_result(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        result: Value,
        tmp_addr: Value,
        p: Value,
        l: Value,
        c: Value,
    ) -> Result<(), String> {
        let (vp, vl) = Self::emit_fat_bytes_ptr_len(builder, ctx, p, l, c, Some(tmp_addr))?;
        Self::emit_debug_push(builder, ctx, result, vp, vl)?;
        let free_ref = Self::declare_str_free(ctx, builder)?;
        builder.ins().call(free_ref, &[p, c]);
        Ok(())
    }

    /// One `__ryo_str_push(result, suffix_ptr, suffix_len)` step of
    /// the repr chain.
    pub(crate) fn emit_debug_push(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        result: Value,
        ptr: Value,
        len: Value,
    ) -> Result<(), String> {
        let push_ref = Self::declare_runtime_fn(
            ctx,
            builder,
            "__ryo_str_push",
            &[ctx.int_type, ctx.int_type, types::I64],
            &[],
        )?;
        builder.ins().call(push_ref, &[result, ptr, len]);
        Ok(())
    }

    /// Push a read-only .rodata piece (already defined) onto the repr.
    fn push_debug_data(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        result: Value,
        data_id: DataId,
        len: usize,
    ) -> Result<(), String> {
        let data_ref = ctx.module.declare_data_in_func(data_id, builder.func);
        let ptr = builder.ins().symbol_value(ctx.int_type, data_ref);
        let len_v = builder.ins().iconst(types::I64, len as i64);
        Self::emit_debug_push(builder, ctx, result, ptr, len_v)
    }

    /// Push a compiler-static text piece (punctuation): deduped per
    /// module through the guard-message data cache. Shared with enum
    /// Debug rendering (M11).
    pub(crate) fn push_debug_static(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        result: Value,
        text: &'static str,
    ) -> Result<(), String> {
        let data_id = Self::store_guard_msg(ctx.module, ctx.data_ctx, ctx.guard_msg_data, text)?;
        Self::push_debug_data(builder, ctx, result, data_id, text.len())
    }

    /// Push a field name: deduped per module through the interned
    /// string-literal data cache, keyed on the field's `StringId`.
    /// Shared with enum Debug rendering (M11: enum and variant names).
    pub(crate) fn push_debug_name(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        result: Value,
        name: StringId,
    ) -> Result<(), String> {
        let text = ctx.pool.str(name);
        let data_id = store_string(name, text, ctx.module, ctx.data_ctx, ctx.string_data)?;
        Self::push_debug_data(builder, ctx, result, data_id, text.len())
    }

    /// Destructuring assignment (M10): `pattern = rhs`. The rhs value is
    /// its slot address; per plan field the arm either moves the field
    /// out into the fresh binding's slot — 24-byte header copy for
    /// `str`/`bytes`, field-wise copy for nested structs (never byte-wise:
    /// the ASan rule), scalar store for Copy fields — or, for a wildcard,
    /// destroys the field inline (`emit_field_drop`). The ownership pass
    /// scheduled NOTHING for the wildcard fields and no whole-struct Free
    /// for the shell; the only scheduled Frees target the bound fields'
    /// owner tokens, which lower through the bindings registered here.
    pub(crate) fn emit_destructure(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        r: TirRef,
    ) -> Result<Terminator, String> {
        let view = ctx.tir.destructure_view(r);
        let owners = ctx.tir.destructure_bound_owner_refs(r);
        let rhs_addr = Self::eval_inst_struct(builder, ctx, view.rhs)?;
        let shape = ctx.pool.struct_view(ctx.tir.inst(view.rhs).ty);
        let mut owner_idx = 0;
        for field in &view.fields {
            let sf = shape.fields[field.field_index as usize];
            let field_addr = if sf.offset == 0 {
                rhs_addr
            } else {
                builder.ins().iadd_imm_s(rhs_addr, i64::from(sf.offset))
            };
            match field.bind {
                None => {
                    if ctx.pool.needs_drop(sf.ty) {
                        Self::emit_field_drop(builder, ctx, field_addr, 0, sf.ty)?;
                    }
                }
                Some(id) => {
                    let token = owners[owner_idx];
                    owner_idx += 1;
                    let name = id;
                    Self::bind_field_move(builder, ctx, name, field_addr, sf.ty, Some(token))?;
                }
            }
        }
        Ok(Terminator::None)
    }

    /// Register one field binding moved (or deep-copied) out of an
    /// aggregate slot into storage the binding owns, in the same shape
    /// `VarDecl` produces (fat SSA
    /// triples for `str`/`bytes`, a slot address for structs and enums, a
    /// scalar `Variable` for Copy fields) so every later read / scheduled
    /// free finds the binding where it expects it. Shared by M10
    /// destructuring (`emit_destructure`) and M12 match arms
    /// (`codegen/match_.rs`) — the binding prologue is identical, only
    /// the caller's slot/offset source differs.
    ///
    /// The field's owner token (`token`), when present, caches the same
    /// value: the token instruction is never evaluated, and the
    /// end-of-statement free sweep gates on a cached repr for the Free's
    /// target before firing a sub-expression-anchored Free. Match Copy
    /// bindings pass `None` — sema's owner-token convention emits a
    /// token only per by-move binding, so nothing is cached for them.
    pub(crate) fn bind_field_move(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        name: BindingId,
        field_addr: Value,
        field_ty: TypeId,
        token: Option<TirRef>,
    ) -> Result<(), String> {
        Self::bind_field(builder, ctx, name, field_addr, field_ty, token, false)
    }

    pub(crate) fn bind_field_deep_copy(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        name: BindingId,
        field_addr: Value,
        field_ty: TypeId,
        token: Option<TirRef>,
    ) -> Result<(), String> {
        Self::bind_field(builder, ctx, name, field_addr, field_ty, token, true)
    }

    fn bind_field(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        name: BindingId,
        field_addr: Value,
        field_ty: TypeId,
        token: Option<TirRef>,
        deep: bool,
    ) -> Result<(), String> {
        match ctx.pool.kind(field_ty) {
            TypeKind::Str | TypeKind::Bytes => {
                let ptr = builder
                    .ins()
                    .load(ctx.int_type, MemFlagsData::trusted(), field_addr, 0);
                let len = builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), field_addr, 8);
                let cap = builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), field_addr, 16);
                let (ptr, len, cap) = if deep {
                    Self::emit_fat_deep_copy(builder, ctx, field_addr, ptr, len, cap, field_ty)?
                } else {
                    (ptr, len, cap)
                };
                let var_ptr = builder.declare_var(ctx.int_type);
                let var_len = builder.declare_var(types::I64);
                let var_cap = builder.declare_var(types::I64);
                builder.def_var(var_ptr, ptr);
                builder.def_var(var_len, len);
                builder.def_var(var_cap, cap);
                Self::write_slot(
                    &mut ctx.fat_locals,
                    &mut ctx.fat_locals_undo,
                    name,
                    Some(super::FatLocals {
                        binding: Some(name),
                        ptr: var_ptr,
                        len: var_len,
                        cap: var_cap,
                        home: None,
                        home_inline: false,
                    }),
                );
                if let Some(token) = token {
                    let storage =
                        Self::read_slot(&ctx.fat_locals, name).expect("bound payload storage");
                    ctx.fat_binding_storage[name.index()] = Some(storage);
                    Self::cache_repr(
                        ctx,
                        token,
                        if matches!(ctx.pool.kind(field_ty), TypeKind::Bytes) {
                            ValueRepr::Bytes { ptr, len, cap }
                        } else {
                            ValueRepr::Str { ptr, len, cap }
                        },
                    );
                }
                Ok(())
            }
            TypeKind::View(_) => {
                Err("view struct field reached codegen; sema Rule 6 rejects it".to_string())
            }
            TypeKind::Struct | TypeKind::AnonStruct => {
                let slot = Self::struct_slot(builder, ctx, field_ty);
                let dst = builder.ins().stack_addr(ctx.int_type, slot, 0);
                if deep {
                    Self::emit_struct_deep_copy(builder, ctx, dst, field_addr, field_ty)?;
                } else {
                    Self::emit_struct_copy(builder, ctx, dst, field_addr, field_ty)?;
                }
                let var = builder.declare_var(ctx.int_type);
                builder.def_var(var, dst);
                Self::write_slot(
                    &mut ctx.struct_locals,
                    &mut ctx.struct_locals_undo,
                    name,
                    Some(var),
                );
                if let Some(token) = token {
                    ctx.aggregate_binding_storage[name.index()] = Some(var);
                    Self::cache_repr(ctx, token, ValueRepr::Struct { addr: dst });
                }
                Ok(())
            }
            TypeKind::Enum
            | TypeKind::DeclaredError
            | TypeKind::ErrorSet
            | TypeKind::ErrorUnion => {
                let slot = Self::enum_slot(builder, ctx, field_ty);
                let dst = builder.ins().stack_addr(ctx.int_type, slot, 0);
                if deep {
                    Self::emit_enum_deep_copy(builder, ctx, dst, field_addr, field_ty)?;
                } else {
                    Self::emit_enum_copy(builder, ctx, dst, field_addr, field_ty)?;
                }
                let var = builder.declare_var(ctx.int_type);
                builder.def_var(var, dst);
                Self::write_slot(
                    &mut ctx.struct_locals,
                    &mut ctx.struct_locals_undo,
                    name,
                    Some(var),
                );
                if let Some(token) = token {
                    ctx.aggregate_binding_storage[name.index()] = Some(var);
                    Self::cache_repr(ctx, token, ValueRepr::Enum { addr: dst });
                }
                Ok(())
            }
            _ => {
                let cl_ty = cranelift_type_for(field_ty, ctx.pool, ctx.int_type);
                let val = builder
                    .ins()
                    .load(cl_ty, MemFlagsData::trusted(), field_addr, 0);
                let var = builder.declare_var(cl_ty);
                builder.def_var(var, val);
                // Defensive: a same-scope redefinition must not inherit a
                // stale fact from the shadowed binding (mirrors VarDecl).
                Self::write_slot(&mut ctx.range_facts, &mut ctx.range_facts_undo, name, None);
                Self::write_slot(&mut ctx.locals, &mut ctx.locals_undo, name, Some(var));
                if let Some(token) = token {
                    ctx.aggregate_binding_storage[name.index()] = Some(var);
                    Self::cache_repr(ctx, token, ValueRepr::Scalar(val));
                }
                Ok(())
            }
        }
    }
}

/// Returns `true` if `ty` is a 24-byte fat owner (`str` or `bytes`,
/// M8.4.2) in the pool.
///
/// Callers use this to gate multi-value (fat-pointer) paths before
/// reaching `cranelift_type_for`, where a fat type is a caller bug.
pub(crate) fn is_fat_type(ty: TypeId, pool: &InternPool) -> bool {
    matches!(pool.kind(ty), TypeKind::Str | TypeKind::Bytes)
}

/// True for the aggregate struct kinds — M9 named and M10 anonymous.
/// Their values are memory-first (stack-slot addresses,
/// `ValueRepr::Struct`), so params/returns ride the slot-address /
/// sret ABI and these types must never reach `cranelift_type_for`.
pub(crate) fn is_struct_type(ty: TypeId, pool: &InternPool) -> bool {
    matches!(pool.kind(ty), TypeKind::Struct | TypeKind::AnonStruct)
}

/// True when instruction `r` produces its fat result through a
/// slot-out call (`emit_slot_out_call` or user-call sret) and can
/// therefore write a caller-provided home slot directly. Concat and
/// every fat-returning call qualify — except codegen-inlined builtins
/// (`CodegenNameIds::bool_to_str`), which never touch a slot.
pub(super) fn writes_out_slot_ids(tir: &Tir, ids: &CodegenNameIds, r: TirRef) -> bool {
    match tir.inst(r).tag {
        TirTag::StrConcat | TirTag::BytesConcat => true,
        TirTag::Call => ids.bool_to_str != Some(tir.call_view(r).name),
        _ => false,
    }
}

/// `#[cfg(test)]` three-arg form of [`writes_out_slot_ids`]: resolves
/// the ids from the pool per call (test-only, so the probe cost is
/// irrelevant) and exists because the unit test in `tests.rs` pins
/// this exact signature.
#[cfg(test)]
pub(crate) fn writes_out_slot(tir: &Tir, pool: &InternPool, r: TirRef) -> bool {
    writes_out_slot_ids(tir, &CodegenNameIds::resolve(pool), r)
}

impl<M: Module> Codegen<M> {
    /// Call a slot-out runtime producer: allocate a 24-byte slot (or
    /// use the caller-provided `out_slot` — a fat binding's canonical
    /// home when the result initializes one), pass its address as
    /// arg 0, then load the tagged (ptr, len, cap) triple. The runtime
    /// writes the full slot (SSO tag, headroom cap) — codegen never
    /// derives cap anymore.
    ///
    /// The reload loads run either way: their values feed the
    /// `ValueRepr` cache the free sweep keys on. For a home-backed
    /// binding they are short-lived (never `def_var`'d), so regalloc
    /// never grows a second spill slot next to the home.
    pub(crate) fn emit_slot_out_call(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        fn_name: &'static str,
        args: &[(Type, Value)],
        out_slot: Option<StackSlot>,
    ) -> Result<(Value, Value, Value), String> {
        Self::emit_slot_out_call_impl(builder, ctx, fn_name, args, out_slot, true)
    }

    /// `emit_slot_out_call` for runtime producers whose out-slot is the
    /// LAST parameter instead of the first — the spec pins out-last for
    /// `ryo_process_argv(i, out)` and `ryo_getenv(key_ptr, key_len,
    /// out)`, whose signatures the runtime's own tests call directly.
    /// Slot sizing, `out_slot` honoring, and the tagged-triple reload
    /// are identical to [`Self::emit_slot_out_call`]; only the
    /// parameter position differs, so both delegate to one
    /// implementation.
    pub(crate) fn emit_slot_out_call_out_last(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        fn_name: &'static str,
        args: &[(Type, Value)],
        out_slot: Option<StackSlot>,
    ) -> Result<(Value, Value, Value), String> {
        Self::emit_slot_out_call_impl(builder, ctx, fn_name, args, out_slot, false)
    }

    fn emit_slot_out_call_impl(
        builder: &mut FunctionBuilder,
        ctx: &mut FunctionContext<'_, M>,
        fn_name: &'static str,
        args: &[(Type, Value)],
        out_slot: Option<StackSlot>,
        out_first: bool,
    ) -> Result<(Value, Value, Value), String> {
        let slot = out_slot.unwrap_or_else(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                STR_SLOT_SIZE,
                3,
            ))
        });
        let addr = builder.ins().stack_addr(ctx.int_type, slot, 0);
        let mut param_tys = Vec::with_capacity(args.len() + 1);
        let mut call_args = Vec::with_capacity(args.len() + 1);
        if out_first {
            param_tys.push(ctx.int_type);
            call_args.push(addr);
        }
        param_tys.extend(args.iter().map(|(ty, _)| *ty));
        call_args.extend(args.iter().map(|(_, v)| *v));
        if !out_first {
            param_tys.push(ctx.int_type);
            call_args.push(addr);
        }
        let func_ref = Self::declare_runtime_fn(ctx, builder, fn_name, &param_tys, &[])?;
        builder.ins().call(func_ref, &call_args);
        let ptr = builder
            .ins()
            .load(ctx.int_type, MemFlagsData::trusted(), addr, 0);
        let len = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), addr, 8);
        let cap = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), addr, 16);
        Ok((ptr, len, cap))
    }
}
