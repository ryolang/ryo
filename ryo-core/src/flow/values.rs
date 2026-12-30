use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;

use crate::artifact::StampHasher;
use crate::declaration::DeclId;
use crate::extra::ExtraValue;
use crate::tir::{BindingTable, CallView, Span, Tir, TirData, TirParam, TirRef, TypedInst};
use crate::types::StringId;
use std::collections::HashSet;

/// Body-local computed value identity, distinct from its source `TirRef`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ValueId(NonZeroU32);

impl ValueId {
    pub fn from_tir(value: TirRef) -> Self {
        Self(NonZeroU32::new(value.raw()).expect("ValueId must be non-zero"))
    }

    pub fn from_raw(raw: u32) -> Self {
        Self(NonZeroU32::new(raw).expect("ValueId must be non-zero"))
    }

    pub fn raw(self) -> u32 {
        self.0.get()
    }

    pub fn index(self) -> usize {
        self.raw() as usize
    }

    pub fn source(self) -> TirRef {
        TirRef::from_raw(self.raw())
    }

    pub fn param(index: usize) -> Self {
        Self::from_tir(TirRef::param(index))
    }

    pub fn is_param(self) -> bool {
        self.raw() > u32::MAX / 2
    }

    pub fn as_param_index(self) -> Option<u32> {
        self.is_param().then(|| u32::MAX - self.raw())
    }
}

impl From<TirRef> for ValueId {
    fn from(value: TirRef) -> Self {
        Self::from_tir(value)
    }
}

impl From<&TirRef> for ValueId {
    fn from(value: &TirRef) -> Self {
        Self::from_tir(*value)
    }
}

impl From<&ValueId> for ValueId {
    fn from(value: &ValueId) -> Self {
        *value
    }
}

impl From<ValueId> for TirRef {
    fn from(value: ValueId) -> Self {
        value.source()
    }
}

impl From<&ValueId> for TirRef {
    fn from(value: &ValueId) -> Self {
        value.source()
    }
}

impl PartialEq<TirRef> for ValueId {
    fn eq(&self, other: &TirRef) -> bool {
        self.source() == *other
    }
}

impl PartialEq<ValueId> for TirRef {
    fn eq(&self, other: &ValueId) -> bool {
        *self == other.source()
    }
}

impl ExtraValue for ValueId {
    fn from_extra(raw: u32) -> Self {
        Self::from_tir(TirRef::from_raw(raw))
    }

    fn try_from_extra(raw: u32) -> Option<Self> {
        NonZeroU32::new(raw).map(Self)
    }

    fn to_extra(self) -> u32 {
        self.raw()
    }
}

/// Typed operations and payloads owned by Flow after publication.
#[derive(Debug, Clone)]
pub struct ValueTable {
    source_stamp: u64,
    decl: DeclId,
    name: StringId,
    params: Vec<TirParam>,
    bindings: BindingTable,
    contains_match: bool,
    direct_catch_matches: HashSet<ValueId>,
    pub(super) instructions: Vec<TypedInst<ValueId>>,
    extra: Vec<u32>,
    spans: Vec<Span>,
}

impl ValueTable {
    pub fn from_tir(tir: &Tir) -> Self {
        Self::from_tir_with_stamp(tir, tir.representation_stamp())
    }

    pub(super) fn from_tir_with_stamp(tir: &Tir, source_stamp: u64) -> Self {
        let instructions = tir
            .instructions
            .iter()
            .map(|inst| TypedInst {
                tag: inst.tag,
                ty: inst.ty,
                data: inst.data.map_refs(ValueId::from_tir),
            })
            .collect();
        Self {
            source_stamp,
            decl: tir.decl,
            name: tir.name,
            params: tir.params.clone(),
            bindings: tir.bindings().clone(),
            contains_match: tir.contains_match,
            direct_catch_matches: tir
                .direct_catch_matches
                .iter()
                .map(|value| ValueId::from_tir(*value))
                .collect(),
            instructions,
            extra: tir.extra.clone(),
            spans: tir.spans.clone(),
        }
    }

    pub(super) fn require_source(&self, source_stamp: u64) -> Result<(), String> {
        if self.source_stamp != source_stamp {
            return Err("Flow value arena belongs to a different typed body version".into());
        }
        Ok(())
    }

    pub(super) fn representation_stamp(&self) -> u64 {
        let mut hash = StampHasher::default();
        self.extra.hash(&mut hash);
        for inst in &self.instructions {
            (inst.tag as u8).hash(&mut hash);
            inst.ty.hash(&mut hash);
            std::mem::discriminant(&inst.data).hash(&mut hash);
            match inst.data {
                TirData::None => {}
                TirData::Int(value) => value.hash(&mut hash),
                TirData::Float(value) => value.to_bits().hash(&mut hash),
                TirData::Str(id) => id.hash(&mut hash),
                TirData::Var(id) => id.hash(&mut hash),
                TirData::Bool(value) => value.hash(&mut hash),
                TirData::UnOp(value) => value.hash(&mut hash),
                TirData::BinOp { lhs, rhs } => (lhs, rhs).hash(&mut hash),
                TirData::Slice { base, start, end } => (base, start, end).hash(&mut hash),
                TirData::FieldAccess {
                    object,
                    field_index,
                } => (object, field_index).hash(&mut hash),
                TirData::Extra(range) => (range.offset, range.len).hash(&mut hash),
            }
        }
        for span in &self.spans {
            span.source.hash(&mut hash);
            span.start.hash(&mut hash);
            span.end.hash(&mut hash);
        }
        hash.finish()
    }

    pub fn len(&self) -> usize {
        self.instructions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.instructions.len() <= 1
    }

    pub fn decl(&self) -> DeclId {
        self.decl
    }

    pub fn name(&self) -> StringId {
        self.name
    }

    pub fn params(&self) -> &[TirParam] {
        &self.params
    }

    pub fn binding_name(&self, id: crate::tir::BindingId) -> StringId {
        self.bindings
            .get(id)
            .expect("Flow variable operation must reference a registered binding")
            .name
    }

    pub fn is_direct_catch_match(&self, id: ValueId) -> bool {
        self.direct_catch_matches.contains(&id)
    }

    pub fn direct_catch_matches(&self) -> impl Iterator<Item = ValueId> + '_ {
        self.direct_catch_matches.iter().copied()
    }

    pub fn contains_match(&self) -> bool {
        self.contains_match
    }

    pub fn iter(&self) -> std::slice::Iter<'_, TypedInst<ValueId>> {
        self.instructions.iter()
    }

    pub fn inst(&self, id: ValueId) -> &TypedInst<ValueId> {
        &self.instructions[id.index()]
    }

    pub fn source(&self, id: ValueId) -> TirRef {
        id.source()
    }

    pub fn span(&self, id: ValueId) -> Span {
        self.spans[id.index()]
    }

    pub fn call_view(&self, id: ValueId) -> CallView<'_, ValueId> {
        let range = match self.inst(id).data {
            TirData::Extra(range) => range,
            _ => unreachable!("Call must carry InstData::Extra"),
        };
        crate::tir::call_extra::decode_value(&self.extra[range.as_range()])
    }

    pub fn try_call_view(&self, id: ValueId) -> Result<CallView<'_, ValueId>, String> {
        let inst = self
            .get(id)
            .ok_or_else(|| format!("Flow value {id:?} has no operation"))?;
        let range = match inst.data {
            TirData::Extra(range) => range,
            _ => return Err(format!("Flow call {id:?} has malformed call payload")),
        };
        let words = self
            .extra
            .get(
                range
                    .try_as_range()
                    .ok_or_else(|| format!("Flow call {id:?} has malformed call payload"))?,
            )
            .ok_or_else(|| format!("Flow call {id:?} has malformed call payload"))?;
        crate::tir::call_extra::try_decode_value(words)
            .ok_or_else(|| format!("Flow call {id:?} has malformed call payload"))
    }

    pub fn match_view(&self, id: ValueId) -> crate::tir::MatchView<'_, ValueId> {
        self.try_match_view(id).expect("valid Flow match payload")
    }

    pub fn try_match_view(
        &self,
        id: ValueId,
    ) -> Result<crate::tir::MatchView<'_, ValueId>, String> {
        let inst = self
            .get(id)
            .ok_or_else(|| format!("Flow value {id:?} has no operation"))?;
        if inst.tag != crate::tir::TirTag::Match {
            return Err(format!("Flow value {id:?} is not a match"));
        }
        let range = match inst.data {
            TirData::Extra(range) => range,
            _ => return Err(format!("Flow match {id:?} has malformed payload")),
        };
        let words = self
            .extra
            .get(
                range
                    .try_as_range()
                    .ok_or_else(|| format!("Flow match {id:?} has malformed payload"))?,
            )
            .ok_or_else(|| format!("Flow match {id:?} has malformed payload"))?;
        if words.len() < 2 || ValueId::try_from_extra(words[0]).is_none() {
            return Err(format!("Flow match {id:?} has malformed payload"));
        }
        crate::tir::try_decode_match_view(words, inst.ty, self.instructions.len())
    }

    pub(super) fn require_shape(&self, id: ValueId) -> Result<(), String> {
        let inst = self
            .get(id)
            .ok_or_else(|| format!("Flow value {id:?} has no operation"))?;
        use crate::tir::TirTag as Tag;
        let valid = match inst.data {
            TirData::None => matches!(
                inst.tag,
                Tag::Unreachable | Tag::Break | Tag::Continue | Tag::ReturnVoid
            ),
            TirData::Int(_) => inst.tag == Tag::IntConst,
            TirData::Float(_) => inst.tag == Tag::FloatConst,
            TirData::Str(_) => matches!(inst.tag, Tag::StrConst | Tag::BytesConst),
            TirData::Bool(_) => inst.tag == Tag::BoolConst,
            TirData::Var(_) => inst.tag == Tag::Var,
            TirData::UnOp(_) => matches!(
                inst.tag,
                Tag::StrLen
                    | Tag::INeg
                    | Tag::FNeg
                    | Tag::ToView
                    | Tag::ViewAsOwner
                    | Tag::DebugRepr
                    | Tag::ErrorMessage
                    | Tag::Return
                    | Tag::ExprStmt
                    | Tag::BoolNot
                    | Tag::ErrorUnionCoerce
            ),
            TirData::BinOp { .. } => matches!(
                inst.tag,
                Tag::IAdd
                    | Tag::ISub
                    | Tag::IMul
                    | Tag::ISDiv
                    | Tag::IMod
                    | Tag::ICmpEq
                    | Tag::ICmpNe
                    | Tag::ICmpLt
                    | Tag::ICmpLe
                    | Tag::ICmpGt
                    | Tag::ICmpGe
                    | Tag::StrConcat
                    | Tag::StrCmpEq
                    | Tag::StrCmpNe
                    | Tag::BytesConcat
                    | Tag::BytesCmpEq
                    | Tag::BytesCmpNe
                    | Tag::BytesIndex
                    | Tag::StructEq
                    | Tag::StructNe
                    | Tag::EnumEq
                    | Tag::EnumNe
                    | Tag::FAdd
                    | Tag::FSub
                    | Tag::FMul
                    | Tag::FDiv
                    | Tag::FCmpEq
                    | Tag::FCmpNe
                    | Tag::FCmpLt
                    | Tag::FCmpLe
                    | Tag::FCmpGt
                    | Tag::FCmpGe
                    | Tag::BoolAnd
                    | Tag::BoolOr
            ),
            TirData::Slice { .. } => inst.tag == Tag::Slice,
            TirData::FieldAccess { .. } => inst.tag == Tag::FieldAccess,
            TirData::Extra(_) => matches!(
                inst.tag,
                Tag::Call
                    | Tag::VarDecl
                    | Tag::Assign
                    | Tag::CompoundAssign
                    | Tag::WhileLoop
                    | Tag::ForRange
                    | Tag::StructLit
                    | Tag::EnumLit
                    | Tag::FieldAssign
                    | Tag::CompoundFieldAssign
                    | Tag::Destructure
                    | Tag::Match
                    | Tag::IfStmt
            ),
        };
        if !valid {
            return Err(format!(
                "Flow value {id:?} payload does not match instruction tag {:?}",
                inst.tag
            ));
        }
        Ok(())
    }

    pub fn enum_lit_view(
        &self,
        id: ValueId,
    ) -> crate::tir::enum_lit_extra::EnumLitView<'_, ValueId> {
        let range = match self.inst(id).data {
            TirData::Extra(range) => range,
            _ => unreachable!("EnumLit must carry TirData::Extra"),
        };
        crate::tir::enum_lit_extra::decode(&self.extra[range.as_range()])
    }

    fn payload(&self, id: ValueId) -> &[u32] {
        let range = match self.inst(id).data {
            TirData::Extra(range) => range,
            _ => unreachable!("operation must carry TirData::Extra"),
        };
        self.extra_words(range).expect("valid Flow payload")
    }

    pub fn var_decl_view(&self, id: ValueId) -> crate::tir::VarDeclView<ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::VarDecl);
        crate::tir::var_decl_extra::decode_value(self.payload(id))
    }

    pub fn assign_view(&self, id: ValueId) -> crate::tir::AssignView<ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::Assign);
        crate::tir::assign_extra::decode_value(self.payload(id))
    }

    pub fn compound_assign_view(&self, id: ValueId) -> crate::tir::CompoundAssignView<ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::CompoundAssign);
        crate::tir::compound_assign_extra::decode_value(self.payload(id))
    }

    pub fn field_assign_view(&self, id: ValueId) -> crate::tir::FieldAssignView<ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::FieldAssign);
        crate::tir::field_assign_extra::decode_value(self.payload(id))
    }

    pub fn compound_field_assign_view(
        &self,
        id: ValueId,
    ) -> crate::tir::CompoundFieldAssignView<ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::CompoundFieldAssign);
        crate::tir::compound_field_assign_extra::decode_value(self.payload(id))
    }

    pub fn if_stmt_view(&self, id: ValueId) -> crate::tir::TirIfStmtView<'_, ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::IfStmt);
        crate::tir::if_stmt_extra::decode_value(self.payload(id))
    }

    pub fn while_loop_view(&self, id: ValueId) -> crate::tir::WhileLoopView<'_, ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::WhileLoop);
        crate::tir::while_loop_extra::decode_value(self.payload(id))
    }

    pub fn for_range_view(&self, id: ValueId) -> crate::tir::ForRangeView<'_, ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::ForRange);
        crate::tir::for_range_extra::decode_value(self.payload(id))
    }

    pub fn struct_lit_view(&self, id: ValueId) -> crate::tir::StructLitView<'_, ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::StructLit);
        crate::tir::struct_lit_extra::decode_value(self.payload(id))
    }

    pub fn destructure_view(&self, id: ValueId) -> crate::tir::DestructureView<ValueId> {
        debug_assert_eq!(self.inst(id).tag, crate::tir::TirTag::Destructure);
        crate::tir::destructure_extra::decode_value(self.payload(id))
    }

    pub fn match_by_move_owner_refs(
        &self,
        id: ValueId,
        pool: &crate::types::InternPool,
    ) -> Vec<ValueId> {
        let count = self
            .match_view(id)
            .arms()
            .flat_map(|arm| arm.bindings())
            .filter(|binding| !pool.is_copy(binding.ty))
            .count();
        self.preceding_values(id, count)
    }

    pub fn destructure_bound_owner_refs(&self, id: ValueId) -> Vec<ValueId> {
        let count = self
            .destructure_view(id)
            .fields
            .iter()
            .filter(|field| field.bind.is_some())
            .count();
        self.preceding_values(id, count)
    }

    fn preceding_values(&self, id: ValueId, count: usize) -> Vec<ValueId> {
        let start = id
            .index()
            .checked_sub(count)
            .expect("owner tokens precede their operation");
        (start..id.index())
            .map(|index| {
                let value = ValueId::from_tir(TirRef::from_raw(
                    u32::try_from(index).expect("Flow value index fits u32"),
                ));
                debug_assert_eq!(self.inst(value).tag, crate::tir::TirTag::FieldAccess);
                value
            })
            .collect()
    }

    pub fn get(&self, id: ValueId) -> Option<&TypedInst<ValueId>> {
        (!id.is_param())
            .then(|| self.instructions.get(id.index()))
            .flatten()
    }

    pub(super) fn extra_words(&self, range: crate::extra::ExtraRange) -> Result<&[u32], String> {
        let range = range
            .try_as_range()
            .ok_or_else(|| "Flow value payload range overflows".to_string())?;
        self.extra
            .get(range)
            .ok_or_else(|| "Flow value payload range is out of bounds".to_string())
    }

    fn wire_value(words: &[u32], index: usize) -> Result<ValueId, String> {
        let raw = *words
            .get(index)
            .ok_or_else(|| "Flow value payload is truncated".to_string())?;
        ValueId::try_from_extra(raw)
            .ok_or_else(|| "Flow value payload contains a zero handle".into())
    }

    pub(super) fn extra_value_at(
        &self,
        range: crate::extra::ExtraRange,
        index: usize,
    ) -> Option<ValueId> {
        let words = self.extra_words(range).ok()?;
        Self::wire_value(words, index).ok()
    }

    pub(super) fn extra_binding_at(
        &self,
        range: crate::extra::ExtraRange,
        index: usize,
    ) -> Option<crate::tir::BindingId> {
        let words = self.extra_words(range).ok()?;
        let raw = *words.get(index)?;
        Some(crate::tir::BindingId::from_index(raw as usize))
    }

    pub fn walk_child_operands(
        &self,
        id: ValueId,
        f: &mut impl FnMut(ValueId) -> Result<(), String>,
    ) -> Result<(), String> {
        self.walk_operands(id, f)?;
        let inst = self
            .get(id)
            .ok_or_else(|| format!("Flow value {id:?} has no operation"))?;
        if matches!(
            inst.tag,
            crate::tir::TirTag::BoolAnd | crate::tir::TirTag::BoolOr
        ) && let TirData::BinOp { lhs, rhs } = inst.data
        {
            f(lhs)?;
            f(rhs)?;
        }
        match inst.tag {
            crate::tir::TirTag::Match => {
                let view = self.try_match_view(id)?;
                f(view.scrutinee)?;
                for arm in view.arms() {
                    if let crate::tir::MatchBodyView::Expr(body) = arm.body {
                        f(body)?;
                    }
                }
            }
            crate::tir::TirTag::IfStmt => {
                let view = self.if_stmt_view(id);
                f(view.cond)?;
                for arm in &view.elif_branches {
                    f(arm.cond)?;
                }
            }
            crate::tir::TirTag::WhileLoop => f(self.while_loop_view(id).cond)?,
            crate::tir::TirTag::ForRange => {
                let view = self.for_range_view(id);
                f(view.start)?;
                f(view.end)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn walk_operands(
        &self,
        id: ValueId,
        f: &mut impl FnMut(ValueId) -> Result<(), String>,
    ) -> Result<(), String> {
        let inst = self
            .get(id)
            .ok_or_else(|| format!("Flow value {id:?} has no operation"))?;
        if matches!(
            inst.tag,
            crate::tir::TirTag::BoolAnd | crate::tir::TirTag::BoolOr
        ) {
            return Ok(());
        }
        match inst.data {
            TirData::UnOp(value) => f(value)?,
            TirData::BinOp { lhs, rhs } => {
                f(lhs)?;
                f(rhs)?;
            }
            TirData::Slice { base, start, end } => {
                f(base)?;
                if let Some(start) = start {
                    f(start)?;
                }
                if let Some(end) = end {
                    f(end)?;
                }
            }
            TirData::FieldAccess { object, .. } => f(object)?,
            TirData::Extra(range) => {
                let words = self.extra_words(range)?;
                match inst.tag {
                    crate::tir::TirTag::Call => {
                        let view = crate::tir::call_extra::try_decode_value::<ValueId>(words)
                            .ok_or_else(|| format!("Flow call {id:?} has a malformed payload"))?;
                        for arg in view.args {
                            f(arg)?;
                        }
                    }
                    crate::tir::TirTag::StructLit => {
                        let count = *words
                            .get(1)
                            .ok_or_else(|| "Flow struct payload is truncated".to_string())?
                            as usize;
                        let end = 2usize
                            .checked_add(count.checked_mul(2).ok_or_else(|| {
                                "Flow struct payload length overflows".to_string()
                            })?)
                            .ok_or_else(|| "Flow struct payload length overflows".to_string())?;
                        if words.len() != end {
                            return Err("Flow struct payload has an invalid length".into());
                        }
                        for pair in words[2..].as_chunks::<2>().0 {
                            f(Self::wire_value(pair, 1)?)?;
                        }
                    }
                    crate::tir::TirTag::EnumLit => {
                        let view = crate::tir::enum_lit_extra::try_decode::<ValueId>(words)
                            .ok_or_else(|| format!("Flow enum {id:?} has a malformed payload"))?;
                        for (_, value) in view.fields() {
                            f(value)?;
                        }
                    }
                    crate::tir::TirTag::VarDecl => f(Self::wire_value(words, 2)?)?,
                    crate::tir::TirTag::Assign => f(Self::wire_value(words, 1)?)?,
                    crate::tir::TirTag::CompoundAssign => f(Self::wire_value(words, 2)?)?,
                    crate::tir::TirTag::FieldAssign => {
                        f(Self::wire_value(words, 0)?)?;
                        f(Self::wire_value(words, 1)?)?;
                    }
                    crate::tir::TirTag::CompoundFieldAssign => {
                        f(Self::wire_value(words, 0)?)?;
                        f(Self::wire_value(words, 2)?)?;
                    }
                    crate::tir::TirTag::Destructure => f(Self::wire_value(words, 0)?)?,
                    _ => {}
                }
            }
            TirData::None
            | TirData::Int(_)
            | TirData::Float(_)
            | TirData::Str(_)
            | TirData::Bool(_)
            | TirData::Var(_) => {}
        }
        Ok(())
    }
}
