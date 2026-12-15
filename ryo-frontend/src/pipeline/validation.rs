use ryo_core::tir::Tir;
use ryo_core::types::InternPool;

fn require_valid_type(pool: &InternPool, ty: ryo_core::types::TypeId) -> Result<(), String> {
    let kind = pool
        .checked_kind(ty)
        .ok_or_else(|| format!("invalid type handle {}", ty.raw()))?;
    match kind {
        ryo_core::types::TypeKind::Struct if !pool.is_defined_struct(ty) => {
            Err(format!("incomplete nominal type {}", ty.raw()))
        }
        ryo_core::types::TypeKind::Enum | ryo_core::types::TypeKind::DeclaredError
            if !pool.is_defined_nominal(ty) =>
        {
            Err(format!("incomplete nominal type {}", ty.raw()))
        }
        _ => Ok(()),
    }
}

fn literal_payload_type(
    tir: &Tir,
    inst: &ryo_core::tir::TypedInst,
    r: ryo_core::tir::TirRef,
) -> Result<ryo_core::types::TypeId, String> {
    let malformed = || {
        format!(
            "malformed literal payload in declaration {:?} at instruction {}",
            tir.decl,
            r.index()
        )
    };
    match inst.tag {
        ryo_core::tir::TirTag::StructLit => tir
            .try_struct_lit_view(r)
            .map(|view| view.ty)
            .ok_or_else(malformed),
        ryo_core::tir::TirTag::EnumLit => tir
            .try_enum_lit_view(r)
            .map(|view| view.ty)
            .ok_or_else(malformed),
        _ => unreachable!("literal payload type called for non-literal instruction"),
    }
}

fn require_literal_fields_exactly_once(
    entries: impl Iterator<Item = (u32, ryo_core::tir::TirRef)>,
    expected: usize,
) -> Result<(), String> {
    let mut seen = vec![false; expected];
    let mut count = 0;
    for (field_index, _) in entries {
        let Some(slot) = seen.get_mut(field_index as usize) else {
            return Err("literal field index is out of range".into());
        };
        if std::mem::replace(slot, true) {
            return Err("literal fields must initialize every declared field exactly once".into());
        }
        count += 1;
    }
    if count != expected {
        return Err("literal fields must initialize every declared field exactly once".into());
    }
    Ok(())
}

fn valid_instruction_ref(raw: u32, instruction_count: usize) -> bool {
    raw != 0 && (raw as usize) < instruction_count
}

fn valid_string_handle(pool: &InternPool, name: ryo_core::types::StringId, utf8: bool) -> bool {
    (name.raw() as usize) < pool.string_count()
        && (!utf8 || std::str::from_utf8(pool.bytes_payload(name)).is_ok())
}

fn require_valid_string_handle(
    pool: &InternPool,
    name: ryo_core::types::StringId,
    utf8: bool,
) -> Result<(), String> {
    if valid_string_handle(pool, name, utf8) {
        Ok(())
    } else {
        Err(format!("invalid string handle {}", name.raw()))
    }
}

fn ref_list_end(words: &[u32], pos: usize, instruction_count: usize) -> Option<usize> {
    let count = *words.get(pos)? as usize;
    let refs_start = pos.checked_add(1)?;
    let end = refs_start.checked_add(count)?;
    if end > words.len()
        || words[refs_start..end]
            .iter()
            .any(|&raw| !valid_instruction_ref(raw, instruction_count))
    {
        return None;
    }
    Some(end)
}

fn if_stmt_shape_valid(words: &[u32], instruction_count: usize) -> bool {
    if !words
        .first()
        .is_some_and(|&raw| valid_instruction_ref(raw, instruction_count))
    {
        return false;
    }
    let Some(mut pos) = ref_list_end(words, 1, instruction_count) else {
        return false;
    };
    let Some(&elif_count) = words.get(pos) else {
        return false;
    };
    pos += 1;
    for _ in 0..elif_count {
        if !words
            .get(pos)
            .is_some_and(|&raw| valid_instruction_ref(raw, instruction_count))
        {
            return false;
        }
        let Some(next) = ref_list_end(words, pos + 1, instruction_count) else {
            return false;
        };
        pos = next;
    }
    let Some(&has_else) = words.get(pos) else {
        return false;
    };
    pos += 1;
    if has_else != 0 {
        let Some(next) = ref_list_end(words, pos, instruction_count) else {
            return false;
        };
        pos = next;
    }
    pos == words.len()
}

fn tag_payload_shape_valid(inst: &ryo_core::tir::TypedInst) -> bool {
    use ryo_core::tir::{TirData, TirTag};
    match inst.tag {
        TirTag::IntConst => matches!(inst.data, TirData::Int(_)),
        TirTag::FloatConst => matches!(inst.data, TirData::Float(_)),
        TirTag::BoolConst => matches!(inst.data, TirData::Bool(_)),
        TirTag::StrConst | TirTag::BytesConst => matches!(inst.data, TirData::Str(_)),
        TirTag::Var => matches!(inst.data, TirData::Var(_)),
        TirTag::IAdd
        | TirTag::ISub
        | TirTag::IMul
        | TirTag::ISDiv
        | TirTag::IMod
        | TirTag::ICmpEq
        | TirTag::ICmpNe
        | TirTag::ICmpLt
        | TirTag::ICmpLe
        | TirTag::ICmpGt
        | TirTag::ICmpGe
        | TirTag::StrConcat
        | TirTag::StrCmpEq
        | TirTag::StrCmpNe
        | TirTag::BytesConcat
        | TirTag::BytesCmpEq
        | TirTag::BytesCmpNe
        | TirTag::BytesIndex
        | TirTag::StructEq
        | TirTag::StructNe
        | TirTag::EnumEq
        | TirTag::EnumNe
        | TirTag::FAdd
        | TirTag::FSub
        | TirTag::FMul
        | TirTag::FDiv
        | TirTag::FCmpEq
        | TirTag::FCmpNe
        | TirTag::FCmpLt
        | TirTag::FCmpLe
        | TirTag::FCmpGt
        | TirTag::FCmpGe
        | TirTag::BoolAnd
        | TirTag::BoolOr => matches!(inst.data, TirData::BinOp { .. }),
        TirTag::StrLen
        | TirTag::INeg
        | TirTag::FNeg
        | TirTag::ToView
        | TirTag::ViewAsOwner
        | TirTag::DebugRepr
        | TirTag::ErrorMessage
        | TirTag::Return
        | TirTag::ExprStmt
        | TirTag::BoolNot
        | TirTag::ErrorUnionCoerce => matches!(inst.data, TirData::UnOp(_)),
        TirTag::Slice => matches!(inst.data, TirData::Slice { .. }),
        TirTag::FieldAccess => matches!(inst.data, TirData::FieldAccess { .. }),
        TirTag::ReturnVoid | TirTag::Break | TirTag::Continue | TirTag::Unreachable => {
            matches!(inst.data, TirData::None)
        }
        TirTag::Call
        | TirTag::VarDecl
        | TirTag::Assign
        | TirTag::CompoundAssign
        | TirTag::IfStmt
        | TirTag::WhileLoop
        | TirTag::ForRange
        | TirTag::StructLit
        | TirTag::EnumLit
        | TirTag::FieldAssign
        | TirTag::CompoundFieldAssign
        | TirTag::Destructure
        | TirTag::Match => matches!(inst.data, TirData::Extra(_)),
    }
}

fn extra_shape_valid(tir: &Tir, inst: &ryo_core::tir::TypedInst) -> bool {
    match inst.tag {
        ryo_core::tir::TirTag::Call
        | ryo_core::tir::TirTag::StructLit
        | ryo_core::tir::TirTag::EnumLit
        | ryo_core::tir::TirTag::Match
        | ryo_core::tir::TirTag::Destructure
        | ryo_core::tir::TirTag::VarDecl
        | ryo_core::tir::TirTag::Assign
        | ryo_core::tir::TirTag::CompoundAssign
        | ryo_core::tir::TirTag::FieldAssign
        | ryo_core::tir::TirTag::CompoundFieldAssign
        | ryo_core::tir::TirTag::WhileLoop
        | ryo_core::tir::TirTag::ForRange
        | ryo_core::tir::TirTag::IfStmt => {}
        _ => return true,
    }
    let ryo_core::tir::TirData::Extra(range) = inst.data else {
        return false;
    };
    let Some(range) = range.try_as_range() else {
        return false;
    };
    let Some(words) = tir.extra.get(range) else {
        return false;
    };
    let instruction_count = tir.instructions.len();
    match inst.tag {
        ryo_core::tir::TirTag::VarDecl => {
            words.len() == 3 && valid_instruction_ref(words[2], instruction_count)
        }
        ryo_core::tir::TirTag::Assign => {
            words.len() == 2 && valid_instruction_ref(words[1], instruction_count)
        }
        ryo_core::tir::TirTag::CompoundAssign => {
            words.len() == 3 && words[1] <= 4 && valid_instruction_ref(words[2], instruction_count)
        }
        ryo_core::tir::TirTag::FieldAssign => {
            words.len() == 2
                && valid_instruction_ref(words[0], instruction_count)
                && valid_instruction_ref(words[1], instruction_count)
        }
        ryo_core::tir::TirTag::CompoundFieldAssign => {
            words.len() == 3
                && valid_instruction_ref(words[0], instruction_count)
                && words[1] <= 4
                && valid_instruction_ref(words[2], instruction_count)
        }
        ryo_core::tir::TirTag::WhileLoop => {
            valid_instruction_ref(words[0], instruction_count)
                && ref_list_end(words, 1, instruction_count) == Some(words.len())
        }
        ryo_core::tir::TirTag::ForRange => {
            words
                .get(1)
                .is_some_and(|&raw| valid_instruction_ref(raw, instruction_count))
                && words
                    .get(2)
                    .is_some_and(|&raw| valid_instruction_ref(raw, instruction_count))
                && ref_list_end(words, 3, instruction_count) == Some(words.len())
        }
        ryo_core::tir::TirTag::IfStmt => if_stmt_shape_valid(words, instruction_count),
        _ => true,
    }
}

pub(super) fn require_valid_types(tir: &Tir, pool: &InternPool) -> Result<(), String> {
    if tir.spans.len() != tir.instructions.len() {
        return Err(format!(
            "instruction/span count mismatch in declaration {:?}: {} instructions, {} spans",
            tir.decl,
            tir.instructions.len(),
            tir.spans.len()
        ));
    }
    require_valid_string_handle(pool, tir.name, true)?;
    for name in tir
        .params
        .iter()
        .map(|param| param.name)
        .chain(tir.bindings().iter().map(|binding| binding.name))
    {
        require_valid_string_handle(pool, name, true)?;
    }
    let mut types = std::iter::once(tir.return_type)
        .chain(tir.params.iter().map(|param| param.ty))
        .chain(tir.bindings().iter().map(|binding| binding.ty))
        .chain(tir.instructions.iter().skip(1).map(|inst| inst.ty));
    types.try_for_each(|ty| require_valid_type(pool, ty))?;
    for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
        let r = ryo_core::tir::TirRef::from_raw(
            u32::try_from(index).expect("TIR instruction index exceeds u32"),
        );
        if let ryo_core::tir::TirData::Extra(range) = inst.data
            && (range.len == 0 || range.try_as_range().is_none())
        {
            return Err(format!(
                "malformed instruction payload in declaration {:?} at instruction {}",
                tir.decl, index
            ));
        }
        if !tag_payload_shape_valid(inst) || !extra_shape_valid(tir, inst) {
            return Err(format!(
                "malformed instruction payload in declaration {:?} at instruction {}",
                tir.decl, index
            ));
        }
        match inst.tag {
            ryo_core::tir::TirTag::StrConst | ryo_core::tir::TirTag::BytesConst => {
                let ryo_core::tir::TirData::Str(name) = inst.data else {
                    unreachable!("string payload shape was already validated")
                };
                require_valid_string_handle(
                    pool,
                    name,
                    inst.tag == ryo_core::tir::TirTag::StrConst,
                )?;
            }
            _ => {}
        }
        let payload_ty = match inst.tag {
            ryo_core::tir::TirTag::StructLit | ryo_core::tir::TirTag::EnumLit => {
                literal_payload_type(tir, inst, r)?
            }
            ryo_core::tir::TirTag::Match => {
                let view = tir.try_match_view(r).ok_or_else(|| {
                    format!(
                        "malformed match payload in declaration {:?} at instruction {}",
                        tir.decl, index
                    )
                })?;
                let scrutinee_ty = tir.instructions[view.scrutinee.index()].ty;
                for arm in view.arms() {
                    let variant = if pool.is_error(scrutinee_ty) || pool.is_never(scrutinee_ty) {
                        None
                    } else if let ryo_core::tir::Discriminant::Variant(index) = arm.discriminant {
                        if !matches!(
                            pool.kind(scrutinee_ty),
                            ryo_core::types::TypeKind::Enum
                                | ryo_core::types::TypeKind::DeclaredError
                                | ryo_core::types::TypeKind::ErrorSet
                                | ryo_core::types::TypeKind::ErrorUnion
                        ) {
                            return Err(format!(
                                "match variant index {index} has no enum layout in type {}",
                                scrutinee_ty.raw()
                            ));
                        }
                        let Some(variant) =
                            pool.enum_view(scrutinee_ty).variants().nth(index as usize)
                        else {
                            return Err(format!(
                                "match variant index {index} is out of range for type {}",
                                scrutinee_ty.raw()
                            ));
                        };
                        Some(variant)
                    } else {
                        None
                    };
                    if let ryo_core::tir::Discriminant::Str(name) = arm.discriminant {
                        require_valid_string_handle(pool, name, true)?;
                    }
                    for (guard_index, literal) in arm.guards() {
                        if let ryo_core::ast::LitPattern::Str(name) = literal {
                            require_valid_string_handle(pool, name, true)?;
                        }
                        if pool.is_error(scrutinee_ty) || pool.is_never(scrutinee_ty) {
                            continue;
                        }
                        let fields = match pool.kind(scrutinee_ty) {
                            ryo_core::types::TypeKind::Struct
                            | ryo_core::types::TypeKind::AnonStruct => {
                                &pool.struct_view(scrutinee_ty).fields
                            }
                            _ => return Err("match guards require a struct scrutinee".into()),
                        };
                        let Some(field) = fields.get(guard_index as usize) else {
                            return Err(format!(
                                "match guard field index {guard_index} is out of range for type {}",
                                scrutinee_ty.raw()
                            ));
                        };
                        let literal_ty = match literal {
                            ryo_core::ast::LitPattern::Int(_) => pool.int(),
                            ryo_core::ast::LitPattern::Str(_) => pool.str_(),
                            ryo_core::ast::LitPattern::Bool(_) => pool.bool_(),
                        };
                        if !pool.compatible(literal_ty, field.ty) {
                            return Err(format!(
                                "match guard type mismatch for field {guard_index}: expected {}, found {}",
                                pool.display(field.ty),
                                pool.display(literal_ty)
                            ));
                        }
                    }
                    for binding in arm.bindings() {
                        require_valid_type(pool, binding.ty)?;
                        if let Some(variant) = &variant {
                            let Some(field) = variant.fields.get(binding.field_index as usize)
                            else {
                                return Err(format!(
                                    "match binding field index {} is out of range for variant {:?}",
                                    binding.field_index, arm.discriminant
                                ));
                            };
                            if !pool.compatible(binding.ty, field.ty) {
                                return Err(format!(
                                    "match binding type mismatch for field {}: expected {}, found {}",
                                    binding.field_index,
                                    pool.display(field.ty),
                                    pool.display(binding.ty)
                                ));
                            }
                        } else if matches!(
                            pool.kind(scrutinee_ty),
                            ryo_core::types::TypeKind::Struct
                                | ryo_core::types::TypeKind::AnonStruct
                        ) {
                            let fields = &pool.struct_view(scrutinee_ty).fields;
                            let Some(field) = fields.get(binding.field_index as usize) else {
                                return Err(format!(
                                    "match binding field index {} is out of range for type {}",
                                    binding.field_index,
                                    scrutinee_ty.raw()
                                ));
                            };
                            if !pool.compatible(binding.ty, field.ty) {
                                return Err(format!(
                                    "match binding type mismatch for field {}: expected {}, found {}",
                                    binding.field_index,
                                    pool.display(field.ty),
                                    pool.display(binding.ty)
                                ));
                            }
                        } else if !pool.is_error(scrutinee_ty) && !pool.is_never(scrutinee_ty) {
                            return Err(format!(
                                "match binding field {} has no payload layout in type {}",
                                binding.field_index,
                                scrutinee_ty.raw()
                            ));
                        }
                    }
                }
                continue;
            }
            ryo_core::tir::TirTag::Destructure => {
                let view = tir.try_destructure_view(r).ok_or_else(|| {
                    format!(
                        "malformed destructure payload in declaration {:?} at instruction {}",
                        tir.decl, index
                    )
                })?;
                for field in &view.fields {
                    require_valid_type(pool, field.ty)?;
                }
                let rhs_ty = tir.instructions[view.rhs.index()].ty;
                if matches!(
                    pool.kind(rhs_ty),
                    ryo_core::types::TypeKind::Struct | ryo_core::types::TypeKind::AnonStruct
                ) {
                    let fields = &pool.struct_view(rhs_ty).fields;
                    let mut seen = vec![false; fields.len()];
                    for field in &view.fields {
                        let Some(slot) = seen.get_mut(field.field_index as usize) else {
                            return Err(format!(
                                "destructure field index {} is out of range for type {}",
                                field.field_index,
                                rhs_ty.raw()
                            ));
                        };
                        if std::mem::replace(slot, true) {
                            return Err(format!(
                                "destructure field index {} is selected more than once",
                                field.field_index
                            ));
                        }
                        let source_ty = fields[field.field_index as usize].ty;
                        if !pool.compatible(field.ty, source_ty) {
                            return Err(format!(
                                "destructure field type mismatch for field {}: expected {}, found {}",
                                field.field_index,
                                pool.display(source_ty),
                                pool.display(field.ty)
                            ));
                        }
                    }
                    if seen.iter().any(|selected| !selected) {
                        return Err(
                            "destructure fields must select every declared field exactly once"
                                .into(),
                        );
                    }
                }
                continue;
            }
            _ => continue,
        };
        if payload_ty != inst.ty {
            return Err(format!(
                "literal type mismatch in declaration {:?} at instruction {}: instruction type {}, payload type {}",
                tir.decl,
                index,
                inst.ty.raw(),
                payload_ty.raw()
            ));
        }
        let kind = pool
            .checked_kind(payload_ty)
            .expect("literal type was already validated");
        let valid_kind = match inst.tag {
            ryo_core::tir::TirTag::StructLit => {
                matches!(
                    kind,
                    ryo_core::types::TypeKind::Struct | ryo_core::types::TypeKind::AnonStruct
                )
            }
            ryo_core::tir::TirTag::EnumLit => matches!(
                kind,
                ryo_core::types::TypeKind::Enum
                    | ryo_core::types::TypeKind::DeclaredError
                    | ryo_core::types::TypeKind::ErrorSet
                    | ryo_core::types::TypeKind::ErrorUnion
            ),
            _ => unreachable!("literal type kind checked for non-literal instruction"),
        };
        if !valid_kind {
            return Err(format!(
                "literal type kind mismatch in declaration {:?} at instruction {}: type {}",
                tir.decl,
                index,
                payload_ty.raw()
            ));
        }
        match inst.tag {
            ryo_core::tir::TirTag::StructLit => {
                let view = tir
                    .try_struct_lit_view(r)
                    .expect("literal view was already validated");
                let fields = &pool.struct_view(payload_ty).fields;
                if let Some((invalid, _)) = view
                    .fields()
                    .find(|&(field_index, _)| field_index as usize >= fields.len())
                {
                    return Err(format!(
                        "literal field index {invalid} is out of range for type {}",
                        payload_ty.raw()
                    ));
                }
                require_literal_fields_exactly_once(view.fields(), fields.len())?;
                if view.fields().any(|(_, operand)| {
                    !valid_instruction_ref(operand.raw(), tir.instructions.len())
                }) {
                    return Err("dangling literal operand".into());
                }
                for (field_index, operand) in view.fields() {
                    if operand.index() >= r.index() {
                        continue;
                    }
                    let actual = tir.instructions[operand.index()].ty;
                    if !pool.compatible(actual, fields[field_index as usize].ty) {
                        return Err(format!(
                            "literal field type mismatch for field {field_index}: expected {}, found {}",
                            pool.display(fields[field_index as usize].ty),
                            pool.display(actual)
                        ));
                    }
                }
            }
            ryo_core::tir::TirTag::EnumLit => {
                let view = tir
                    .try_enum_lit_view(r)
                    .expect("literal view was already validated");
                let Some(variant) = pool
                    .enum_view(payload_ty)
                    .variants()
                    .nth(view.variant_index as usize)
                else {
                    return Err(format!(
                        "literal variant index {} is out of range for type {}",
                        view.variant_index,
                        payload_ty.raw()
                    ));
                };
                if let Some((invalid, _)) = view
                    .fields()
                    .find(|&(field_index, _)| field_index as usize >= variant.fields.len())
                {
                    return Err(format!(
                        "literal field index {invalid} is out of range for variant {}",
                        view.variant_index
                    ));
                }
                require_literal_fields_exactly_once(view.fields(), variant.fields.len())?;
                if view.fields().any(|(_, operand)| {
                    !valid_instruction_ref(operand.raw(), tir.instructions.len())
                }) {
                    return Err("dangling literal operand".into());
                }
                for (field_index, operand) in view.fields() {
                    if operand.index() >= r.index() {
                        continue;
                    }
                    let actual = tir.instructions[operand.index()].ty;
                    if !pool.compatible(actual, variant.fields[field_index as usize].ty) {
                        return Err(format!(
                            "literal field type mismatch for field {field_index}: expected {}, found {}",
                            pool.display(variant.fields[field_index as usize].ty),
                            pool.display(actual)
                        ));
                    }
                }
            }
            _ => unreachable!("literal layout checked for non-literal instruction"),
        }
    }
    Ok(())
}

pub(super) fn require_valid_call_names(tir: &Tir, pool: &InternPool) -> Result<(), String> {
    for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
        if inst.tag != ryo_core::tir::TirTag::Call {
            continue;
        }
        let r = ryo_core::tir::TirRef::from_raw(
            u32::try_from(index).expect("TIR instruction index exceeds u32"),
        );
        let view = tir.try_call_view(r).ok_or_else(|| {
            format!(
                "malformed call payload in declaration {:?} at instruction {}",
                tir.decl, index
            )
        })?;
        if view
            .args
            .iter()
            .any(|operand| !valid_instruction_ref(operand.raw(), tir.instructions.len()))
        {
            return Err("dangling call operand".into());
        }
        let name = view.name;
        if (name.raw() as usize) >= pool.string_count()
            || std::str::from_utf8(pool.bytes_payload(name)).is_err()
        {
            return Err(format!("invalid call name in declaration {:?}", tir.decl));
        }
        if let Some(arity) = ryo_core::builtins::runtime_callee_arity(name, pool)
            && view.args.len() != arity
        {
            return Err(format!(
                "runtime call arity mismatch in declaration {:?}: expected {}, found {}",
                tir.decl,
                arity,
                view.args.len()
            ));
        }
    }
    Ok(())
}

pub(super) fn require_def_before_use(tir: &Tir, pool: &InternPool) -> Result<(), String> {
    let body = tir
        .body
        .try_as_range()
        .and_then(|range| tir.extra.get(range))
        .ok_or_else(|| format!("malformed top-level body in declaration {:?}", tir.decl))?;
    if let Some(&raw) = body
        .iter()
        .find(|&&raw| !valid_instruction_ref(raw, tir.instructions.len()))
    {
        return Err(format!(
            "invalid top-level body statement reference {} in declaration {:?}",
            raw, tir.decl
        ));
    }
    for (index, _) in tir.instructions.iter().enumerate().skip(1) {
        let r = ryo_core::tir::TirRef::from_raw(
            u32::try_from(index).expect("TIR instruction index exceeds u32"),
        );
        let mut invalid = None;
        let mut statement_operand = None;
        tir.walk_operands(r, &mut |parent, child, kind| {
            if invalid.is_some() || statement_operand.is_some() {
                return;
            }
            if child.raw() == 0 || child.index() >= index {
                invalid = Some(child);
                return;
            }
            let child_inst = tir.instructions[child.index()];
            let parent_inst = tir.instructions[parent.index()];
            let void_if_stmt_context = child_inst.tag == ryo_core::tir::TirTag::IfStmt
                && child_inst.ty == pool.void()
                && (parent_inst.tag == ryo_core::tir::TirTag::ExprStmt
                    || (parent_inst.tag == ryo_core::tir::TirTag::ErrorUnionCoerce
                        && matches!(
                            pool.kind(parent_inst.ty),
                            ryo_core::types::TypeKind::ErrorUnion
                                | ryo_core::types::TypeKind::InferredErrorUnion
                        )
                        && pool.error_union_view(parent_inst.ty).success == pool.void())
                    || (parent_inst.tag == ryo_core::tir::TirTag::Match
                        && parent_inst.ty == pool.void()
                        && tir.match_view(parent).scrutinee != child));
            if kind == ryo_core::tir::ChildKind::Operand
                && (matches!(
                    child_inst.tag,
                    ryo_core::tir::TirTag::VarDecl
                        | ryo_core::tir::TirTag::Assign
                        | ryo_core::tir::TirTag::CompoundAssign
                        | ryo_core::tir::TirTag::FieldAssign
                        | ryo_core::tir::TirTag::CompoundFieldAssign
                        | ryo_core::tir::TirTag::Destructure
                        | ryo_core::tir::TirTag::Return
                        | ryo_core::tir::TirTag::ReturnVoid
                        | ryo_core::tir::TirTag::ExprStmt
                        | ryo_core::tir::TirTag::WhileLoop
                        | ryo_core::tir::TirTag::ForRange
                        | ryo_core::tir::TirTag::Break
                        | ryo_core::tir::TirTag::Continue
                ) || (child_inst.tag == ryo_core::tir::TirTag::IfStmt && !void_if_stmt_context))
            {
                statement_operand = Some(child);
            }
        });
        if let Some(child) = invalid {
            return Err(format!(
                "TIR instruction reference {} must precede parent instruction {} in declaration {:?}",
                child.raw(),
                index,
                tir.decl
            ));
        }
        if let Some(child) = statement_operand {
            return Err(format!(
                "statement-only instruction {} cannot be an operand of instruction {} in declaration {:?}",
                child.raw(),
                index,
                tir.decl
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut stack: Vec<ryo_core::tir::TirRef> = body
        .iter()
        .map(|&raw| ryo_core::tir::TirRef::from_raw(raw))
        .collect();
    while let Some(r) = stack.pop() {
        if !seen.insert(r) {
            return Err(format!(
                "TIR instruction {} has more than one parent in declaration {:?}",
                r.raw(),
                tir.decl
            ));
        }
        if let ryo_core::tir::TirData::FieldAccess {
            object,
            field_index,
        } = tir.instructions[r.index()].data
        {
            let object_ty = tir.instructions[object.index()].ty;
            if matches!(
                pool.kind(object_ty),
                ryo_core::types::TypeKind::Struct | ryo_core::types::TypeKind::AnonStruct
            ) {
                let fields = &pool.struct_view(object_ty).fields;
                if field_index as usize >= fields.len() {
                    return Err(format!(
                        "field index {field_index} is out of range for type {}",
                        object_ty.raw()
                    ));
                }
                let result_ty = tir.instructions[r.index()].ty;
                if !pool.compatible(result_ty, fields[field_index as usize].ty) {
                    return Err(format!(
                        "projection type mismatch for field {field_index}: expected {}, found {}",
                        pool.display(fields[field_index as usize].ty),
                        pool.display(result_ty)
                    ));
                }
            }
        }
        tir.walk_operands(r, &mut |_, child, _| stack.push(child));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
