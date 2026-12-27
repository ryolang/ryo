// ---------- Variable-payload encoding ----------

/// Current `extra.len()` as a checked `u32` — the same overflow
/// rejection `TirBuilder::extra_offset` performs, re-homed with the
/// wire codecs so encoders live outside the builder. `pub(super)` so
/// sibling wire homes (`destructure`) share the checked conversion.
pub(super) fn extra_offset(extra: &[u32]) -> u32 {
    u32::try_from(extra.len()).expect("TIR extra arena exceeded u32::MAX words")
}

/// Convert a length-shaped `usize` (e.g. `args.len()`) to `u32`,
/// panicking on overflow like `TirBuilder::len_u32`.
pub(super) fn len_u32(len: usize) -> u32 {
    u32::try_from(len).expect("TIR list length exceeded u32::MAX")
}

/// Layout in `extra` for [`crate::tir::TirTag::Call`]:
///
/// ```text
///   [0]         context: CompilationContextId raw
///   [1]         index:   DeclId local index
///   [2]         name:    StringId
///   [3]         argc:    u32
///   [4..4+argc] args:    TirRef.raw()
///   [4+argc..4+2*argc] modes: ParamMode (one u32 per arg)
/// ```
///
/// `modes` is stamped by sema from each callee parameter's `mode`
/// field (user functions) or all-`Borrow` (builtins). The ownership
/// pass consumes these modes directly from the `CallView` payload to
/// determine parameter move/borrow conventions.
pub mod call_extra {
    use super::{extra_offset, len_u32};
    use crate::declaration::DeclId;
    use crate::extra::{ExtraList, ExtraRange, ExtraValue};
    use crate::tir::{ParamMode, TirRef};
    use crate::types::StringId;

    pub struct CallView<'a, R = TirRef> {
        pub callee: Option<DeclId>,
        pub name: StringId,
        pub args: ExtraList<'a, R>,
        /// Per-argument call convention, parallel to `args`. Stamped by
        /// sema from each callee parameter's `mode` field.
        pub modes: ExtraList<'a, ParamMode>,
    }

    /// Encode a user `Call` payload into `extra`, returning its range.
    pub fn encode(
        extra: &mut Vec<u32>,
        callee: DeclId,
        name: StringId,
        args: &[TirRef],
        modes: &[ParamMode],
    ) -> ExtraRange {
        let (context, index) = callee.raw_parts();
        encode_raw(extra, context, index, name, args, modes)
    }

    pub fn encode_builtin(
        extra: &mut Vec<u32>,
        name: StringId,
        args: &[TirRef],
        modes: &[ParamMode],
    ) -> ExtraRange {
        let (context, index) = DeclId::BUILTIN.raw_parts();
        encode_raw(extra, context, index, name, args, modes)
    }

    fn encode_raw(
        extra: &mut Vec<u32>,
        context: u32,
        index: u32,
        name: StringId,
        args: &[TirRef],
        modes: &[ParamMode],
    ) -> ExtraRange {
        assert_eq!(
            modes.len(),
            args.len(),
            "TirBuilder::call: one ParamMode per arg"
        );
        let offset = extra_offset(extra);
        extra.extend([context, index, name.raw(), len_u32(args.len())]);
        extra.extend(args.iter().map(|a| a.to_extra()));
        extra.extend(modes.iter().map(|m| m.to_extra()));
        ExtraRange {
            offset,
            len: len_u32(4 + 2 * args.len()),
        }
    }

    pub fn try_decode(words: &[u32]) -> Option<CallView<'_, TirRef>> {
        try_decode_value(words)
    }

    pub fn try_decode_value<R: ExtraValue>(words: &[u32]) -> Option<CallView<'_, R>> {
        let header = words.get(..4)?;
        let argc = header[3] as usize;
        let args_end = 4usize.checked_add(argc)?;
        let end = args_end.checked_add(argc)?;
        if words.len() != end
            || words[4..args_end].contains(&0)
            || words[args_end..end]
                .iter()
                .any(|&mode| ParamMode::from_u32(mode).is_none())
        {
            return None;
        }
        let (builtin_context, builtin_index) = DeclId::BUILTIN.raw_parts();
        let callee = if header[0] == builtin_context && header[1] == builtin_index {
            None
        } else {
            Some(DeclId::from_raw_parts(header[0], header[1]))
        };
        let name = StringId::from_raw(header[2]);
        let args = ExtraList::new(&words[4..args_end]);
        let modes = ExtraList::new(&words[args_end..end]);
        Some(CallView {
            callee,
            name,
            args,
            modes,
        })
    }

    /// Decode a `Call` payload from its words.
    pub fn decode(words: &[u32]) -> CallView<'_, TirRef> {
        decode_value(words)
    }

    pub fn decode_value<'a, R: ExtraValue>(words: &'a [u32]) -> CallView<'a, R> {
        if let Some(&argc) = words.get(3) {
            let argc = argc as usize;
            if let Some(args_end) = 4usize.checked_add(argc)
                && let Some(modes) = words.get(args_end..)
            {
                for &mode in modes {
                    ParamMode::from_u32(mode)
                        .unwrap_or_else(|| unreachable!("call_extra mode word {mode}"));
                }
            }
        }
        try_decode_value(words).expect("malformed Call payload")
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::VarDecl`]:
///
/// ```text
///   [0]  id:      BindingId
///   [1]  flags:   u32  (bit 0 = mutable)
///   [2]  init:    TirRef.raw()
/// ```
///
/// The resolved variable type lives in the `TypedInst.ty` slot.
pub mod var_decl_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraRange, ExtraValue};
    use crate::tir::{BindingId, TirRef};

    pub const FLAG_MUTABLE: u32 = 1 << 0;

    pub struct VarDeclView<R = TirRef> {
        pub id: BindingId,
        pub mutable: bool,
        pub initializer: R,
    }

    pub fn encode(extra: &mut Vec<u32>, id: BindingId, mutable: bool, init: TirRef) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(id.raw());
        extra.push(if mutable { FLAG_MUTABLE } else { 0 });
        extra.push(init.raw());
        ExtraRange {
            offset,
            len: len_u32(3),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> VarDeclView<R> {
        VarDeclView {
            id: BindingId::from_index(words[0] as usize),
            mutable: words[1] & FLAG_MUTABLE != 0,
            initializer: R::from_extra(words[2]),
        }
    }

    pub fn decode(words: &[u32]) -> VarDeclView {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::Assign`]:
///
/// ```text
///   [0]  id:    BindingId
///   [1]  value: TirRef.raw()
/// ```
pub mod assign_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraRange, ExtraValue};
    use crate::tir::{BindingId, TirRef};

    pub struct AssignView<R = TirRef> {
        pub id: BindingId,
        pub value: R,
    }

    pub fn encode(extra: &mut Vec<u32>, id: BindingId, value: TirRef) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(id.raw());
        extra.push(value.raw());
        ExtraRange {
            offset,
            len: len_u32(2),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> AssignView<R> {
        AssignView {
            id: BindingId::from_index(words[0] as usize),
            value: R::from_extra(words[1]),
        }
    }

    pub fn decode(words: &[u32]) -> AssignView {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::CompoundAssign`]:
///
/// ```text
///   [0]  id:    BindingId
///   [1]  op:    u32 (CompoundOp discriminant)
///   [2]  value: TirRef.raw()
/// ```
pub mod compound_assign_extra {
    use super::{extra_offset, len_u32};
    use crate::ast::CompoundOp;
    use crate::extra::{ExtraRange, ExtraValue};
    use crate::tir::{BindingId, TirRef};

    pub struct CompoundAssignView<R = TirRef> {
        pub id: BindingId,
        pub op: CompoundOp,
        pub value: R,
    }

    pub fn encode(
        extra: &mut Vec<u32>,
        id: BindingId,
        op: CompoundOp,
        value: TirRef,
    ) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(id.raw());
        extra.push(op as u32);
        extra.push(value.raw());
        ExtraRange {
            offset,
            len: len_u32(3),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> CompoundAssignView<R> {
        CompoundAssignView {
            id: BindingId::from_index(words[0] as usize),
            op: CompoundOp::from_raw(words[1]),
            value: R::from_extra(words[2]),
        }
    }

    pub fn decode(words: &[u32]) -> CompoundAssignView {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::WhileLoop`]:
///
/// ```text
///   [0]       cond:       TirRef.raw()
///   [1]       body_count: u32
///   [2..2+n]  body stmts: TirRef.raw() each
/// ```
pub mod while_loop_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraList, ExtraRange, ExtraValue};
    use crate::tir::TirRef;

    pub struct WhileLoopView<'a, R = TirRef> {
        pub cond: R,
        pub body: ExtraList<'a, R>,
    }

    /// Encode a `WhileLoop` payload into `extra`, returning its range.
    pub fn encode(extra: &mut Vec<u32>, cond: TirRef, body: &[TirRef]) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(cond.raw());
        extra.push(len_u32(body.len()));
        extra.extend(body.iter().map(|s| s.to_extra()));
        ExtraRange {
            offset,
            len: len_u32(2 + body.len()),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> WhileLoopView<'_, R> {
        WhileLoopView {
            cond: R::from_extra(words[0]),
            body: ExtraList::new(&words[2..]),
        }
    }

    /// Decode a `WhileLoop` payload from its words.
    pub fn decode<'a>(words: &'a [u32]) -> WhileLoopView<'a> {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::ForRange`]:
///
/// ```text
///   [0]       id:         BindingId
///   [1]       start:      TirRef.raw()
///   [2]       end:        TirRef.raw()
///   [3]       body_count: u32
///   [4..4+n]  body stmts: TirRef.raw() each
/// ```
pub mod for_range_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraList, ExtraRange, ExtraValue};
    use crate::tir::{BindingId, TirRef};

    pub struct ForRangeView<'a, R = TirRef> {
        pub id: BindingId,
        pub start: R,
        pub end: R,
        pub body: ExtraList<'a, R>,
    }

    pub fn encode(
        extra: &mut Vec<u32>,
        id: BindingId,
        start: TirRef,
        end: TirRef,
        body: &[TirRef],
    ) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(id.raw());
        extra.push(start.raw());
        extra.push(end.raw());
        extra.push(len_u32(body.len()));
        extra.extend(body.iter().map(|s| s.to_extra()));
        ExtraRange {
            offset,
            len: len_u32(4 + body.len()),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> ForRangeView<'_, R> {
        ForRangeView {
            id: BindingId::from_index(words[0] as usize),
            start: R::from_extra(words[1]),
            end: R::from_extra(words[2]),
            body: ExtraList::new(&words[4..]),
        }
    }

    pub fn decode<'a>(words: &'a [u32]) -> ForRangeView<'a> {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::StructLit`] (M9):
///
/// ```text
///   [0]         struct_ty: TypeId raw
///   [1]         n_fields:  u32
///   [2..2+2*n]  (field_index: u32, value: TirRef.raw()) pairs,
///               sorted by field_index (canonical declaration order;
///               literal field order is irrelevant after sema)
/// ```
pub mod struct_lit_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraRange, ExtraValue};
    use crate::tir::TirRef;
    use crate::types::TypeId;
    use std::marker::PhantomData;

    /// Borrowed view of a [`crate::tir::TirTag::StructLit`] payload (M9). Fields are
    /// `(field_index, value)` pairs in canonical declaration order.
    pub struct StructLitView<'a, R = TirRef> {
        pub ty: TypeId,
        fields: &'a [u32],
        marker: PhantomData<R>,
    }

    impl<R: ExtraValue> StructLitView<'_, R> {
        /// `(field_index, value)` pairs in canonical declaration order.
        pub fn fields(&self) -> impl ExactSizeIterator<Item = (u32, R)> + '_ {
            self.fields
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| (pair[0], R::from_extra(pair[1])))
        }
    }

    /// Encode a `StructLit` payload into `extra`, returning its range.
    /// `fields` must be sorted by field index — sema sorts before
    /// calling.
    pub fn encode(extra: &mut Vec<u32>, ty: TypeId, fields: &[(u32, TirRef)]) -> ExtraRange {
        debug_assert!(
            fields.windows(2).all(|w| w[0].0 < w[1].0),
            "TirBuilder::struct_lit: fields must be sorted by field index"
        );
        let offset = extra_offset(extra);
        extra.push(ty.raw());
        extra.push(len_u32(fields.len()));
        for &(idx, v) in fields {
            extra.push(idx);
            extra.push(v.raw());
        }
        ExtraRange {
            offset,
            len: len_u32(2 + 2 * fields.len()),
        }
    }

    pub fn try_decode_value<R: ExtraValue>(words: &[u32]) -> Option<StructLitView<'_, R>> {
        let (&ty, &count) = words.first().zip(words.get(1))?;
        let end = 2usize.checked_add((count as usize).checked_mul(2)?)?;
        if words.len() != end
            || words[2..end]
                .as_chunks::<2>()
                .0
                .iter()
                .any(|pair| pair[1] == 0)
            || words[2..end]
                .as_chunks::<2>()
                .0
                .windows(2)
                .any(|pair| pair[0][0] >= pair[1][0])
        {
            return None;
        }
        Some(StructLitView {
            ty: TypeId::from_raw(ty),
            fields: &words[2..end],
            marker: PhantomData,
        })
    }

    pub fn try_decode(words: &[u32]) -> Option<StructLitView<'_>> {
        try_decode_value(words)
    }

    /// Decode a `StructLit` payload from its words.
    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> StructLitView<'_, R> {
        try_decode_value(words).expect("malformed StructLit payload")
    }

    pub fn decode(words: &[u32]) -> StructLitView<'_> {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::FieldAssign`] (M9):
///
/// ```text
///   [0]  target: TirRef.raw() (FieldAccess chain)
///   [1]  value:  TirRef.raw()
/// ```
pub mod field_assign_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraRange, ExtraValue};
    use crate::tir::TirRef;

    /// Decoded view of a [`crate::tir::TirTag::FieldAssign`] payload (M9).
    pub struct FieldAssignView<R = TirRef> {
        pub target: R,
        pub value: R,
    }

    /// Encode a `FieldAssign` payload into `extra`, returning its range.
    /// The field type travels in the `TypedInst.ty` slot.
    pub fn encode(extra: &mut Vec<u32>, target: TirRef, value: TirRef) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(target.raw());
        extra.push(value.raw());
        ExtraRange {
            offset,
            len: len_u32(2),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> FieldAssignView<R> {
        FieldAssignView {
            target: R::from_extra(words[0]),
            value: R::from_extra(words[1]),
        }
    }

    /// Decode a `FieldAssign` payload from its words.
    pub fn decode(words: &[u32]) -> FieldAssignView {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::CompoundFieldAssign`] (M9):
///
/// ```text
///   [0]  target: TirRef.raw() (FieldAccess chain)
///   [1]  op:     u32 (CompoundOp discriminant)
///   [2]  value:  TirRef.raw()
/// ```
pub mod compound_field_assign_extra {
    use super::{extra_offset, len_u32};
    use crate::ast::CompoundOp;
    use crate::extra::{ExtraRange, ExtraValue};
    use crate::tir::TirRef;

    /// Decoded view of a [`crate::tir::TirTag::CompoundFieldAssign`] payload (M9).
    pub struct CompoundFieldAssignView<R = TirRef> {
        pub target: R,
        pub op: CompoundOp,
        pub value: R,
    }

    /// Encode a `CompoundFieldAssign` payload into `extra`, returning
    /// its range. The field type travels in the `TypedInst.ty` slot.
    pub fn encode(
        extra: &mut Vec<u32>,
        target: TirRef,
        op: CompoundOp,
        value: TirRef,
    ) -> ExtraRange {
        let offset = extra_offset(extra);
        extra.push(target.raw());
        extra.push(op as u32);
        extra.push(value.raw());
        ExtraRange {
            offset,
            len: len_u32(3),
        }
    }

    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> CompoundFieldAssignView<R> {
        CompoundFieldAssignView {
            target: R::from_extra(words[0]),
            op: CompoundOp::from_raw(words[1]),
            value: R::from_extra(words[2]),
        }
    }

    /// Decode a `CompoundFieldAssign` payload from its words.
    pub fn decode(words: &[u32]) -> CompoundFieldAssignView {
        decode_value(words)
    }
}

/// Layout in `extra` for [`crate::tir::TirTag::IfStmt`]: the condition, a counted
/// then-list, an elif count, each elif condition followed by a counted
/// body, an else marker (`0` = absent, `1` = present), and the counted
/// else list when present.
pub mod if_stmt_extra {
    use super::{extra_offset, len_u32};
    use crate::extra::{ExtraList, ExtraRange, ExtraValue};
    use crate::tir::TirRef;
    use crate::tir::{read_ref_list_view, skip_ref_list};
    use std::marker::PhantomData;

    #[derive(Clone, Copy)]
    pub struct TirElifView<'a, R = TirRef> {
        pub cond: R,
        pub body: ExtraList<'a, R>,
    }

    #[derive(Clone, Copy)]
    pub struct TirElifList<'a, R = TirRef> {
        words: &'a [u32],
        count: usize,
        marker: PhantomData<R>,
    }

    impl<'a, R: ExtraValue> TirElifList<'a, R> {
        pub fn len(&self) -> usize {
            self.count
        }

        pub fn is_empty(&self) -> bool {
            self.count == 0
        }

        pub fn iter(&self) -> TirElifIter<'a, R> {
            TirElifIter {
                words: self.words,
                pos: 0,
                remaining: self.count,
                marker: PhantomData,
            }
        }
    }

    pub struct TirElifIter<'a, R = TirRef> {
        words: &'a [u32],
        pos: usize,
        remaining: usize,
        marker: PhantomData<R>,
    }

    impl<'a, R: ExtraValue> Iterator for TirElifIter<'a, R> {
        type Item = TirElifView<'a, R>;

        fn next(&mut self) -> Option<Self::Item> {
            if self.remaining == 0 {
                return None;
            }
            let cond = R::from_extra(self.words[self.pos]);
            self.pos += 1;
            let body = read_ref_list_view(self.words, &mut self.pos);
            self.remaining -= 1;
            Some(TirElifView { cond, body })
        }

        fn size_hint(&self) -> (usize, Option<usize>) {
            (self.remaining, Some(self.remaining))
        }
    }

    impl<R: ExtraValue> ExactSizeIterator for TirElifIter<'_, R> {}

    impl<'a, R: ExtraValue> IntoIterator for TirElifList<'a, R> {
        type Item = TirElifView<'a, R>;
        type IntoIter = TirElifIter<'a, R>;

        fn into_iter(self) -> Self::IntoIter {
            TirElifIter {
                words: self.words,
                pos: 0,
                remaining: self.count,
                marker: PhantomData,
            }
        }
    }

    impl<'words, R: ExtraValue> IntoIterator for &TirElifList<'words, R> {
        type Item = TirElifView<'words, R>;
        type IntoIter = TirElifIter<'words, R>;

        fn into_iter(self) -> Self::IntoIter {
            self.iter()
        }
    }

    pub struct TirIfStmtView<'a, R = TirRef> {
        pub cond: R,
        pub then_stmts: ExtraList<'a, R>,
        pub elif_branches: TirElifList<'a, R>,
        pub else_stmts: Option<ExtraList<'a, R>>,
    }

    /// Encode an `IfStmt` payload into `extra`, returning its range.
    pub fn encode(
        extra: &mut Vec<u32>,
        cond: TirRef,
        then_stmts: &[TirRef],
        elif_branches: &[(TirRef, Vec<TirRef>)],
        else_stmts: Option<&[TirRef]>,
    ) -> ExtraRange {
        let elif_words: usize = elif_branches.iter().map(|(_, body)| 2 + body.len()).sum();
        let total =
            1 + 1 + then_stmts.len() + 1 + elif_words + 1 + else_stmts.map_or(0, |s| 1 + s.len());
        extra.reserve(total);

        let offset = extra_offset(extra);
        extra.push(cond.raw());
        push_ref_list(extra, then_stmts);
        extra.push(len_u32(elif_branches.len()));
        for (elif_cond, elif_body) in elif_branches {
            extra.push(elif_cond.raw());
            push_ref_list(extra, elif_body);
        }
        match else_stmts {
            Some(stmts) => {
                extra.push(1);
                push_ref_list(extra, stmts);
            }
            None => {
                extra.push(0);
            }
        }
        ExtraRange {
            offset,
            len: len_u32(extra.len() - offset as usize),
        }
    }

    /// Decode an `IfStmt` payload from its words. The elif region is
    /// pre-scanned to locate the else marker; per-branch refs decode
    /// lazily through the borrowed lists.
    pub fn decode_value<R: ExtraValue>(words: &[u32]) -> TirIfStmtView<'_, R> {
        let mut pos = 1;
        let cond = R::from_extra(words[0]);
        let then_stmts = read_ref_list_view(words, &mut pos);
        let elif_count = words[pos] as usize;
        pos += 1;
        let elif_start = pos;
        for _ in 0..elif_count {
            pos += 1;
            skip_ref_list(words, &mut pos);
        }
        let elif_branches = TirElifList {
            words: &words[elif_start..pos],
            count: elif_count,
            marker: PhantomData,
        };
        let has_else = words[pos] != 0;
        pos += 1;
        let else_stmts = has_else.then(|| read_ref_list_view(words, &mut pos));
        TirIfStmtView {
            cond,
            then_stmts,
            elif_branches,
            else_stmts,
        }
    }

    pub fn decode(words: &[u32]) -> TirIfStmtView<'_> {
        decode_value(words)
    }

    fn push_ref_list(extra: &mut Vec<u32>, refs: &[TirRef]) {
        extra.push(len_u32(refs.len()));
        for r in refs {
            extra.push(r.raw());
        }
    }
}
