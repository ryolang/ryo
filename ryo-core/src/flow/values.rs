use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;

use crate::artifact::StampHasher;
use crate::extra::ExtraValue;
use crate::tir::{CallView, Span, Tir, TirData, TirRef, TypedInst};

/// Body-local computed value identity, distinct from its source `TirRef`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ValueId(NonZeroU32);

impl ValueId {
    pub fn from_tir(value: TirRef) -> Self {
        Self(NonZeroU32::new(value.raw()).expect("ValueId must be non-zero"))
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
    pub(super) instructions: Vec<TypedInst<ValueId>>,
    extra: Vec<u32>,
    spans: Vec<Span>,
}

impl ValueTable {
    pub fn from_tir(tir: &Tir) -> Self {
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
            source_stamp: tir.representation_stamp(),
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
}
