use std::num::NonZeroU32;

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
    instructions: Vec<TypedInst<ValueId>>,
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
            instructions,
            extra: tir.extra.clone(),
            spans: tir.spans.clone(),
        }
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
        crate::tir::call_extra::decode(&self.extra[range.as_range()])
    }
}
