//! Canonical control flow over TIR ("Flow IR"), one per function body.
//!
//! Flow IR is the single authoritative execution structure and
//! storage-identity model shared by the ownership pass and the backend.
//! It is built once from a finished [`Tir`] (post-sema). Flow owns typed
//! operations, `ValueId` operands, explicit joins, and source provenance.
//! Blocks preserve the backend's evaluation order (post-order operands,
//! statements in source order), while availability permits multiple uses of a
//! value instead of TIR's single-parent forest. Published bodies are immutable;
//! transformations build and verify a new version before publishing it.
//!
//! Design rules (see `docs/dev/guide_llm_instructions.md`):
//! flat `Vec` arenas + `Copy` `u32` newtype indices (R1), no pointer
//! trees, exhaustive `match`es on [`Terminator`] (no wildcard — a new
//! control form is a compile error here and at every consumer).
//!
//! The representation contracts Flow IR provides:
//!
//! 1. **Control flow** — indexed [`BlockId`]s with an explicit
//!    [`Terminator`] per block: conditional branches, match dispatch
//!    ([`Terminator::Switch`]) with explicit per-arm blocks and join,
//!    loop headers/backedges, `break`/`continue` with resolved targets,
//!    returns, diverging calls, and plain jumps. A `match` in an
//!    initializer and a statement-level `match` are *both* a `Switch`;
//!    source position is never an execution property.
//! 2. **Storage identity** — [`PlaceId`] indexes distinct storage places.
//!    Parameters, locals, loop variables, and owner tokens carry their
//!    body-local [`BindingId`]; declaration and producer refs retain TIR
//!    provenance, never name-based identity. Anonymous temporaries
//!    ([`Place::Temp`]), match/destructure by-move owner tokens
//!    ([`Place::Token`]), views with their protected owner
//!    ([`Place::View`]), and match results ([`Place::MatchResult`]) remain
//!    distinct from that semantic ID. Per-step [`StepFacts`] record reads,
//!    writes ([`WriteKind`]: init / replace / mutate / field-replace), and
//!    view creation explicitly.
//! 3. **Analysis results** — [`Analysis`] is tri-state: unavailable
//!    information is never conflated with proven absence.
//! 4. **Cleanup lowering** — [`DropOp`] positions destruction explicitly
//!    on execution paths (block start, before/after a step,
//!    pre-terminator); conditionality is block membership, so arm-gated
//!    frees are drops *inside* arm blocks, not metadata-checked anchors.

use hashbrown::HashMap;
use std::ops::Range;

use crate::extra::ExtraRange;
use crate::tir::{BindingId, Span, Tir, TirRef};
use crate::types::{InternPool, StringId, TypeId};

/// Indexed basic block. Blocks are single-entry; steps are listed in
/// evaluation order (see the module header).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u32);

/// Storage identity (see the module header). `Copy`, cheap to pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlaceId(pub u32);

impl BlockId {
    /// Slot-0 sentinel analogue: builders never hand this out.
    pub const NONE: BlockId = BlockId(u32::MAX);
}

/// One evaluated instruction inside a block.
#[derive(Clone, Copy, Debug, Hash)]
pub struct Step {
    /// The Flow value this step evaluates.
    pub inst: ValueId,
    /// Explicit storage facts for this step.
    pub facts: StepFacts,
}

/// Explicit per-step ownership-relevant facts.
#[derive(Clone, Copy, Debug, Default, Hash)]
pub struct StepFacts {
    /// `Var` reads: the place this step reads. Projections
    /// (`FieldAccess`) read their base place. Call/operator arguments
    /// record their reads on their own steps; the *mode* of a call
    /// argument stays on the call's wire (sema-stamped `ParamMode`s).
    pub read: Option<PlaceId>,
    /// Writes (declarations, assignments, in-place mutation, field
    /// replacement, `inout` writeback).
    pub write: Option<PlaceWrite>,
    /// Required `inout` and push-receiver storage. Construction and
    /// publication both validate presence and identity against the call wire.
    pub mutations: Option<ExtraRange>,
    /// `Slice`/`ToView` steps: the view place this step creates; the
    /// protected owner is [`Place::View::base`].
    pub view: Option<PlaceId>,
}

/// A write of a place's storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlaceWrite {
    pub place: PlaceId,
    pub kind: WriteKind,
}

/// What kind of storage update a write performs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WriteKind {
    /// Declaration / first initialization.
    Init,
    /// Full replacement of the place's storage (assignment).
    Replace,
    /// In-place mutation (`push`, compound assign): the storage
    /// identity is preserved.
    Mutate,
    /// Replacement of one field of the base place's aggregate.
    FieldReplace { field: u32 },
    /// `inout` callee-side writeback through the caller's pointer.
    WriteBack,
}

/// A lexical/projected storage identity. Never keyed by name alone:
/// same-named bindings in different scopes are distinct places.
#[derive(Clone, Copy, Debug, Hash)]
pub enum Place<R = ValueId> {
    /// Function parameter, identified by position (never by name —
    /// params shadow and are shadowed like locals).
    Param {
        index: u32,
        binding: BindingId,
        name: StringId,
        ty: TypeId,
    },
    /// A `VarDecl` binding. `decl` is the declaring instruction — the
    /// stable identity across reassignment; shadowing declares a new
    /// `Local`.
    Local {
        decl: R,
        binding: BindingId,
        name: StringId,
        ty: TypeId,
        mutable: bool,
    },
    /// A `for` loop induction variable, owned by the loop instruction.
    LoopVar {
        loop_inst: R,
        binding: BindingId,
        name: StringId,
        ty: TypeId,
    },
    /// An anonymous owned value (concat result, call result, literal
    /// aggregate, …), identified by its producing instruction.
    Temp { producer: R, ty: TypeId },
    /// A match/destructure by-move payload owner token (the
    /// `FieldAccess` instruction sema emits immediately before the
    /// match/destructure). Codegen never evaluates token instructions;
    /// the place table is their identity.
    Token {
        inst: R,
        binding: BindingId,
        name: StringId,
        ty: TypeId,
    },
    /// A `strview`/`bytesview` created by a `Slice`/`ToView` step.
    /// `base` is the protected owner place.
    View {
        producer: R,
        base: PlaceId,
        ty: TypeId,
    },
    /// The joined result storage of a value-position `match`.
    MatchResult { match_inst: R, ty: TypeId },
}

impl<R> Place<R> {
    pub fn map_refs<S>(self, mut map: impl FnMut(R) -> S) -> Place<S> {
        match self {
            Place::Param {
                index,
                binding,
                name,
                ty,
            } => Place::Param {
                index,
                binding,
                name,
                ty,
            },
            Place::Local {
                decl,
                binding,
                name,
                ty,
                mutable,
            } => Place::Local {
                decl: map(decl),
                binding,
                name,
                ty,
                mutable,
            },
            Place::LoopVar {
                loop_inst,
                binding,
                name,
                ty,
            } => Place::LoopVar {
                loop_inst: map(loop_inst),
                binding,
                name,
                ty,
            },
            Place::Temp { producer, ty } => Place::Temp {
                producer: map(producer),
                ty,
            },
            Place::Token {
                inst,
                binding,
                name,
                ty,
            } => Place::Token {
                inst: map(inst),
                binding,
                name,
                ty,
            },
            Place::View { producer, base, ty } => Place::View {
                producer: map(producer),
                base,
                ty,
            },
            Place::MatchResult { match_inst, ty } => Place::MatchResult {
                match_inst: map(match_inst),
                ty,
            },
        }
    }

    /// The declared type carried by the place.
    pub fn ty(&self) -> TypeId {
        match *self {
            Place::Param { ty, .. }
            | Place::Local { ty, .. }
            | Place::LoopVar { ty, .. }
            | Place::Temp { ty, .. }
            | Place::Token { ty, .. }
            | Place::View { ty, .. }
            | Place::MatchResult { ty, .. } => ty,
        }
    }

    /// The body-local semantic binding, when this is declared storage.
    pub fn binding_id(&self) -> Option<BindingId> {
        match *self {
            Place::Param { binding, .. }
            | Place::Local { binding, .. }
            | Place::LoopVar { binding, .. }
            | Place::Token { binding, .. } => Some(binding),
            Place::Temp { .. } | Place::View { .. } | Place::MatchResult { .. } => None,
        }
    }

    /// The source name (a label for diagnostics/spans only — never an
    /// identity key).
    pub fn name(&self) -> StringId {
        match *self {
            Place::Param { name, .. }
            | Place::Local { name, .. }
            | Place::LoopVar { name, .. }
            | Place::Token { name, .. } => name,
            Place::Temp { .. } | Place::View { .. } | Place::MatchResult { .. } => {
                StringId::from_raw(0)
            }
        }
    }

    /// `true` for places that own destruction obligations:
    /// bindings/params/loop vars/temps/tokens/match results whose type
    /// needs drop. Views never own.
    pub fn owns_storage(&self, pool: &InternPool) -> bool {
        !matches!(self, Place::View { .. }) && pool.needs_drop(self.ty())
    }
}

/// A value produced by joining explicit arguments on incoming control-flow edges.
#[derive(Clone, Debug, Hash)]
pub struct Join {
    pub result: ValueId,
    pub target: BlockId,
    pub args: Range<u32>,
}

/// One value argument supplied by `source` to a join.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JoinArg {
    pub value: ValueId,
    pub source: BlockId,
}

/// Explicit block terminator — the exhaustive control-flow enum.
/// Adding a control form is a compile error at every consumer.
#[derive(Clone, Copy, Debug, Hash)]
pub enum Terminator<R = ValueId> {
    /// Unconditional jump.
    Goto { target: BlockId },
    /// Conditional branch (if/elif cascades: `else_` is the next elif's
    /// condition block, the else arm, or a synthetic fallthrough block).
    Branch {
        cond: R,
        then_: BlockId,
        else_: BlockId,
    },
    /// `match` dispatch. `arms` (in TIR written order, wildcard
    /// included) lists each arm's block into `extra`; discriminants are
    /// decoded from the TIR match wire. Falling-through arms end in
    /// `Goto { join }`; diverging arms have no join edge. `join` is
    /// `None` iff every arm diverges (a `never` match) — the
    /// continuation block is then unreachable.
    Switch {
        match_inst: R,
        scrutinee: R,
        arms: ExtraRange,
        join: Option<BlockId>,
    },
    /// `while` loop at the pre-header block; jumps to `header`.
    While { loop_inst: R, header: BlockId },
    /// `for` loop at the pre-header block; jumps to `header`.
    For { loop_inst: R, header: BlockId },
    /// Loop-header condition test for a `while` (cond is a real TIR
    /// instruction evaluated in this block).
    WhileTest {
        loop_inst: R,
        cond: R,
        body: BlockId,
        exit: BlockId,
    },
    /// Loop-header test for a `for` range (condition compares the
    /// induction place against `end`; no TIR condition instruction
    /// exists, which is why this is its own variant).
    ForTest {
        loop_inst: R,
        var: PlaceId,
        end: R,
        body: BlockId,
        exit: BlockId,
    },
    /// End of a loop body: explicit backedge to the header. `inc` names
    /// the induction place a `for` latch increments on the edge
    /// (`None` for `while` loops, which carry no per-edge state).
    Backedge { to: BlockId, inc: Option<PlaceId> },
    /// `break`, with its loop exit block resolved.
    Break { target: BlockId },
    /// `continue`, with its loop header block resolved.
    Continue { target: BlockId },
    /// A call that never returns (`never`-typed — `panic`, …). The
    /// call instruction is the terminator payload; `next` receives the
    /// (unreachable) continuation.
    Call { call: R, next: BlockId },
    /// `return expr`.
    Return { value: R },
    /// `return` in a void function.
    ReturnVoid,
    /// Unreachable code (explicit `Unreachable`, or reached only via
    /// violated exhaustiveness).
    Unreachable,
}

impl<R> Terminator<R> {
    pub fn map_refs<S>(self, mut map: impl FnMut(R) -> S) -> Terminator<S> {
        match self {
            Terminator::Goto { target } => Terminator::Goto { target },
            Terminator::Branch { cond, then_, else_ } => Terminator::Branch {
                cond: map(cond),
                then_,
                else_,
            },
            Terminator::Switch {
                match_inst,
                scrutinee,
                arms,
                join,
            } => Terminator::Switch {
                match_inst: map(match_inst),
                scrutinee: map(scrutinee),
                arms,
                join,
            },
            Terminator::While { loop_inst, header } => Terminator::While {
                loop_inst: map(loop_inst),
                header,
            },
            Terminator::For { loop_inst, header } => Terminator::For {
                loop_inst: map(loop_inst),
                header,
            },
            Terminator::WhileTest {
                loop_inst,
                cond,
                body,
                exit,
            } => Terminator::WhileTest {
                loop_inst: map(loop_inst),
                cond: map(cond),
                body,
                exit,
            },
            Terminator::ForTest {
                loop_inst,
                var,
                end,
                body,
                exit,
            } => Terminator::ForTest {
                loop_inst: map(loop_inst),
                var,
                end: map(end),
                body,
                exit,
            },
            Terminator::Backedge { to, inc } => Terminator::Backedge { to, inc },
            Terminator::Break { target } => Terminator::Break { target },
            Terminator::Continue { target } => Terminator::Continue { target },
            Terminator::Call { call, next } => Terminator::Call {
                call: map(call),
                next,
            },
            Terminator::Return { value } => Terminator::Return { value: map(value) },
            Terminator::ReturnVoid => Terminator::ReturnVoid,
            Terminator::Unreachable => Terminator::Unreachable,
        }
    }
}

/// Tri-state analysis fact: unavailable information is never conflated
/// with proven absence (a missing per-arm read map must not justify
/// refining away a live projection).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Analysis<T> {
    /// The analysis did not produce information for this fact.
    Unavailable,
    /// Proven absent (e.g. this branch provably has no reads).
    Absent,
    Present(T),
}

/// Where a cleanup drop fires. Conditionality is expressed by block
/// membership (an arm-only drop lives in the arm's block).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DropPosition {
    // NOTE: variants documented below.
    /// Start of a block (arm-start payload drops, conditional dead
    /// drops, loop-exit paths).
    BlockStart { block: BlockId },
    /// Before the given step runs (free-before-overwrite).
    BeforeStep { inst: ValueId },
    /// After the given step (last-use destruction).
    AfterStep { inst: ValueId },
    /// Just before a block's terminator (break/continue/return paths).
    PreTerminator { block: BlockId },
    /// After taking one specific control-flow edge.
    AfterEdge { from: BlockId, to: BlockId },
}

impl DropPosition {
    /// The instruction this position is anchored on, when it is a
    /// step/terminator anchor (see [`DropOp`]). Positions that name a
    /// block directly return `None`. Cleanup-lowering scans that reason
    /// about anchor order (coverage, superseded-by-reassign) use this.
    pub fn anchor_inst(self) -> Option<ValueId> {
        match self {
            DropPosition::BeforeStep { inst } | DropPosition::AfterStep { inst } => Some(inst),
            DropPosition::BlockStart { .. }
            | DropPosition::PreTerminator { .. }
            | DropPosition::AfterEdge { .. } => None,
        }
    }
}

/// The if arm blocks recorded while lowering the cascade (see
/// [`Flow::branch_arm_blocks`]). `then_block` is the first `Branch`'s
/// `then_`; each `elif_blocks` entry is the block HOLDING that elif's
/// `Branch` terminator — for a simple condition that is the condition
/// block itself; for a match / `and` / `or` condition (which cut blocks
/// and land their value in a join) it is the condition's join block.
/// The arm body is always that block's `then_` successor. The final
/// block covers BOTH the else body and the else-less fallthrough.
#[derive(Debug, Clone)]
pub struct BranchArms {
    pub then_block: BlockId,
    pub elif_blocks: Vec<BlockId>,
    /// Else body for an if/else; the empty fallthrough block for an
    /// else-less if (the synthetic block that jumps to the join).
    pub else_block: BlockId,
    /// The block after the cascade: every falling-through arm's
    /// `close_region` targets it. Recorded — never derived — so
    /// consumers can bound arm regions without reconstructing the
    /// cascade. Unreachable when every arm diverges (arms never reach
    /// it, so nothing follows the edge).
    pub join: BlockId,
}

/// One explicit destruction operation, produced by cleanup lowering and
/// consumed mechanically by the backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropOp {
    pub position: DropPosition,
    pub target: ValueId,
    /// Release the value currently stored in this binding when specified.
    pub binding: Option<PlaceId>,
    pub span: Span,
}

/// Per-block header: steps are `steps[steps_start..steps_start+steps_len]`
/// in the global [`Flow::steps`] arena, in evaluation order.
/// `steps_start` is stamped on the block's FIRST step emission (blocks
/// created up front in a batch must not capture a creation-time start —
/// their ranges would overlap); a block with `steps_len == 0` never
/// uses `steps_start` and reads back as an empty slice.
#[derive(Clone, Copy, Debug, Hash)]
pub struct FlowBlock {
    pub steps_start: u32,
    pub steps_len: u32,
    /// `true` when the block's entry cannot be reached (dead code after
    /// a return / diverging call, or the continuation of an all-diverge
    /// match). Such blocks have no predecessors.
    pub unreachable: bool,
}

/// One function body's canonical control flow.
#[derive(Debug, Clone)]
pub struct Flow {
    identity: crate::artifact::ArtifactId,
    source_body: crate::artifact::ArtifactId,
    source_stamp: u64,
    content_stamp: u64,
    source_execution_stamp: u64,
    layout_context: crate::artifact::ArtifactId,
    pub entry: BlockId,
    implicit_fallthrough: Option<BlockId>,
    values: ValueTable,
    pub blocks: Vec<FlowBlock>,
    /// Steps in global evaluation order; each block's range is its
    /// header's `steps_start`/`steps_len`.
    pub steps: Vec<Step>,
    /// One terminator per block.
    pub terms: Vec<Terminator>,
    /// Value joins and their flat incoming-edge arguments.
    pub joins: Vec<Join>,
    pub join_args: Vec<JoinArg>,
    forward_order: Vec<BlockId>,
    /// The storage-identity table.
    pub places: Vec<Place>,
    /// Body-local binding identity to its declared type, retained for checked transformations.
    binding_types: Vec<TypeId>,
    /// Body-local binding identity to storage index; distinct from `places`.
    binding_places: Vec<Option<PlaceId>>,
    /// Variable-length payloads (switch arm block lists).
    pub extra: Vec<u32>,
    succs: Vec<Range<u32>>,
    edges: Vec<BlockId>,
    preds: Vec<Range<u32>>,
    redges: Vec<BlockId>,
    /// Dense per-instruction metadata, one alloc per body (R3):
    /// step index, emission order, terminator block, and the
    /// place-table lookups consumers use.
    inst_meta: Vec<InstMeta>,
    uses: UseTable,
    token_places: HashMap<ValueId, Box<[PlaceId]>>,
    /// If/elif/else arm blocks recorded while lowering each `IfStmt`
    /// (see [`BranchArms`]). Consumers never reconstruct the cascade:
    /// conditions that cut blocks (match, `and`/`or`) do not hold their
    /// `Branch` in the condition-entry block.
    branch_arms: HashMap<ValueId, BranchArms>,
    /// Reverse of `inst_meta.term_block` for `IfStmt`s only: the block
    /// holding a cascade's FIRST `Branch` → the `IfStmt` it implements.
    /// A `Branch` without an entry here is a `BoolAnd`/`BoolOr` split or
    /// an elif's branch (none of which carry a payload), never an
    /// if-cascade entry.
    branch_if: HashMap<BlockId, ValueId>,
    /// The structural instruction each block's terminator implements
    /// (IfStmt/Match/loop/Return/Break/…), when one exists — the
    /// reverse of `inst_meta.term_block`, block-dense for O(1) queries.
    term_payload: Vec<Option<ValueId>>,
    place_write_ranges: Vec<Range<u32>>,
    place_write_list: Vec<ValueId>,
}

#[derive(Clone, Copy, Debug, Default)]
struct InstMeta {
    step: Option<u32>,
    order: Option<u32>,
    term_block: Option<u32>,
    /// The innermost lexical statement containing this instruction.
    /// Parameters and virtual values have no metadata slot.
    statement: Option<u32>,
    /// The nearest structural statement or expression containing this instruction.
    statement_parent: Option<u32>,
    /// The block containing this instruction's step (stamped at
    /// `push_step`; `None` for non-stepped instructions). Dense
    /// replacement for scanning `blocks` in `step_block_of`.
    block: Option<u32>,
    local: Option<PlaceId>,
    temp: Option<PlaceId>,
    match_result: Option<PlaceId>,
    loop_var: Option<PlaceId>,
}

mod availability;
pub mod cleanup;
mod facts;
mod inspect;
mod seats;
pub use seats::SeatAnalysis;
mod transform;
mod uses;
mod values;
pub use uses::{UseKind, UseSite, UseTable};
pub use values::{ValueId, ValueTable};
#[cfg(test)]
mod value_tests;
mod version;

impl Flow {
    /// Identity of this execution representation version.
    pub fn identity(&self) -> crate::artifact::ArtifactId {
        self.identity
    }

    pub fn values(&self) -> &ValueTable {
        &self.values
    }

    /// Reject indices interpreted through another interned layout context.
    pub fn require_layout(&self, pool: &InternPool) -> Result<(), String> {
        if self.layout_context != pool.identity() {
            return Err("Flow belongs to a different type and layout context".into());
        }
        Ok(())
    }

    /// Reject a different typed body, even when its indices and name match.
    pub fn require_body(&self, tir: &Tir) -> Result<(), String> {
        if self.source_body != tir.identity() || self.source_stamp != tir.representation_stamp() {
            return Err("Flow belongs to a different typed body version".into());
        }
        let stamp = self.representation_stamp();
        if self.source_execution_stamp != stamp {
            return Err("Flow execution changed after publication; rebuild its source body".into());
        }
        self.require_current_values_at(stamp)
    }

    pub fn require_analysis(&self, pool: &InternPool) -> Result<(), String> {
        self.require_layout(pool)?;
        self.require_current_values()
    }

    fn require_current_values(&self) -> Result<(), String> {
        self.require_current_values_at(self.representation_stamp())
    }

    /// `stamp` must be `self.representation_stamp()`, computed by the caller
    /// when it also needs the stamp for another check.
    fn require_current_values_at(&self, stamp: u64) -> Result<(), String> {
        self.values.require_source(self.source_stamp)?;
        if self.content_stamp != stamp {
            return Err("Flow changed after publication; rebuild its analysis and cleanup".into());
        }
        Ok(())
    }

    fn view_base_place(&self, values: &ValueTable, mut value: ValueId) -> Option<PlaceId> {
        for _ in 0..=values.instructions.len() {
            if let Some(index) = value.as_param_index() {
                return self.places.iter().enumerate().find_map(|(place, candidate)| {
                    matches!(candidate, Place::Param { index: candidate_index, .. } if *candidate_index == index)
                        .then_some(PlaceId(place as u32))
                });
            }
            let inst = *values.get(value)?;
            match inst.data {
                crate::tir::TirData::Var(binding) => return self.resolve(binding),
                crate::tir::TirData::FieldAccess { object, .. } => value = object,
                crate::tir::TirData::UnOp(operand)
                    if matches!(
                        inst.tag,
                        crate::tir::TirTag::ViewAsOwner | crate::tir::TirTag::ToView
                    ) =>
                {
                    value = operand;
                }
                crate::tir::TirData::Slice { base, .. } => value = base,
                _ => return self.temp_of(value.source()),
            }
        }
        None
    }

    pub(super) fn operation_read_place(&self, value: ValueId) -> Option<PlaceId> {
        let inst = *self.values.inst(value);
        if matches!(inst.tag, crate::tir::TirTag::CompoundAssign) {
            let crate::tir::TirData::Extra(range) = inst.data else {
                return None;
            };
            return self
                .values
                .extra_binding_at(range, 0)
                .and_then(|binding| self.resolve(binding));
        }
        if matches!(inst.tag, crate::tir::TirTag::CompoundFieldAssign) {
            let crate::tir::TirData::Extra(range) = inst.data else {
                return None;
            };
            return self
                .values
                .extra_value_at(range, 0)
                .and_then(|target| self.view_base_place(&self.values, target));
        }
        match inst.data {
            crate::tir::TirData::Var(_) | crate::tir::TirData::FieldAccess { .. } => {
                self.view_base_place(&self.values, value)
            }
            crate::tir::TirData::UnOp(_)
                if matches!(
                    inst.tag,
                    crate::tir::TirTag::ViewAsOwner | crate::tir::TirTag::ToView
                ) =>
            {
                self.view_base_place(&self.values, value)
            }
            _ => None,
        }
    }

    pub(super) fn operation_write(&self, value: ValueId) -> Result<Option<PlaceWrite>, String> {
        let inst = *self
            .values
            .get(value)
            .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
        let kind = match inst.tag {
            crate::tir::TirTag::VarDecl => WriteKind::Init,
            crate::tir::TirTag::Assign => WriteKind::Replace,
            crate::tir::TirTag::CompoundAssign => WriteKind::Mutate,
            crate::tir::TirTag::FieldAssign | crate::tir::TirTag::CompoundFieldAssign => {
                let crate::tir::TirData::Extra(range) = inst.data else {
                    return Err(format!(
                        "Flow field write {value:?} has a malformed payload"
                    ));
                };
                let target = self
                    .values
                    .extra_value_at(range, 0)
                    .ok_or_else(|| format!("Flow field write {value:?} has an invalid target"))?;
                let target_inst = self
                    .values
                    .get(target)
                    .ok_or_else(|| format!("Flow field write {value:?} has an invalid target"))?;
                let crate::tir::TirData::FieldAccess { field_index, .. } = target_inst.data else {
                    return Err(format!("Flow field write {value:?} has an invalid target"));
                };
                let base = self
                    .view_base_place(&self.values, target)
                    .ok_or_else(|| format!("Flow field write {value:?} has no base place"))?;
                return Ok(Some(PlaceWrite {
                    place: base,
                    kind: WriteKind::FieldReplace { field: field_index },
                }));
            }
            _ => return Ok(None),
        };
        let crate::tir::TirData::Extra(range) = inst.data else {
            return Err(format!("Flow write {value:?} has a malformed payload"));
        };
        let binding = self
            .values
            .extra_binding_at(range, 0)
            .ok_or_else(|| format!("Flow write {value:?} has no binding"))?;
        let place = self
            .resolve(binding)
            .ok_or_else(|| format!("Flow write {value:?} has no Flow place for write"))?;
        Ok(Some(PlaceWrite { place, kind }))
    }

    pub(super) fn operation_view_base(&self, value: ValueId) -> Option<(PlaceId, TypeId)> {
        let inst = *self.values.get(value)?;
        let base = match (inst.tag, inst.data) {
            (crate::tir::TirTag::Slice, crate::tir::TirData::Slice { base, .. })
            | (crate::tir::TirTag::ToView, crate::tir::TirData::UnOp(base)) => base,
            _ => return None,
        };
        Some((self.view_base_place(&self.values, base)?, inst.ty))
    }

    pub fn require_call_mutations(&self, pool: &InternPool) -> Result<(), String> {
        self.require_layout(pool)?;
        self.require_current_values()?;
        self.validate_call_mutations(pool)
    }

    fn validate_call_mutations(&self, pool: &InternPool) -> Result<(), String> {
        let values = &self.values;
        for step in &self.steps {
            let inst = step.inst;
            if values.inst(inst).tag != crate::tir::TirTag::Call {
                continue;
            }
            let call = values.try_call_view(inst)?;
            let push = matches!(pool.str(call.name), "str_push" | "bytes_push");
            let mut recorded = self.mutations(&step.facts);
            for (index, arg) in call.args.iter().enumerate() {
                if call.modes.get(index) != Some(crate::tir::ParamMode::Inout)
                    && !(push && index == 0)
                {
                    continue;
                }
                let expected = self.view_base_place(values, arg).ok_or_else(|| {
                    format!(
                        "Flow call argument {:?} has no Flow place for required mutation",
                        arg.source()
                    )
                })?;
                if recorded.next() != Some(expected) {
                    return Err(format!(
                        "Flow call {:?} mutation places do not match required argument storage",
                        step.inst
                    ));
                }
            }
            if recorded.next().is_some() {
                return Err(format!(
                    "Flow call {:?} mutation places do not match required argument storage",
                    step.inst
                ));
            }
        }
        for term in &self.terms {
            let Terminator::Call { call: inst, .. } = term else {
                continue;
            };
            let call = values.try_call_view(*inst)?;
            let push = matches!(pool.str(call.name), "str_push" | "bytes_push");
            for (index, arg) in call.args.iter().enumerate() {
                if call.modes.get(index) != Some(crate::tir::ParamMode::Inout)
                    && !(push && index == 0)
                {
                    continue;
                }
                self.view_base_place(values, arg).ok_or_else(|| {
                    format!(
                        "Flow call argument {:?} has no Flow place for required mutation",
                        arg.source()
                    )
                })?;
            }
        }
        Ok(())
    }

    /// Validate semantic storage identities against their originating body.
    pub fn require_bindings(&self, tir: &Tir, pool: &InternPool) -> Result<(), String> {
        self.require_layout(pool)?;
        self.require_body(tir)?;
        if self.binding_places.len() != tir.bindings().len() {
            return Err("Flow binding lookup length does not match its typed body".into());
        }
        for (index, entry) in self.binding_places.iter().enumerate() {
            let Some(place_id) = entry else {
                continue;
            };
            let binding = BindingId::from_index(index);
            let Some(place) = self.places.get(place_id.0 as usize) else {
                return Err(format!(
                    "Flow binding {} lookup has an out-of-bounds place",
                    binding.raw()
                ));
            };
            if place.binding_id() != Some(binding) {
                return Err(format!(
                    "Flow binding {} lookup points to a different binding",
                    binding.raw()
                ));
            }
        }
        let token_owners = if self
            .places
            .iter()
            .any(|place| matches!(place, Place::Token { .. }))
        {
            let mut owners = vec![None; tir.bindings().len()];
            for (index, inst) in tir.instructions.iter().enumerate().skip(1) {
                let r = TirRef::from_raw(
                    u32::try_from(index).expect("TIR instruction index exceeds u32"),
                );
                match inst.tag {
                    crate::tir::TirTag::Match => {
                        for token in tir.match_owner_tokens(r, pool)? {
                            let Some(slot) = owners.get_mut(token.binding.index()) else {
                                return Err(format!(
                                    "TIR references unregistered owner binding {}",
                                    token.binding.raw()
                                ));
                            };
                            *slot = Some((token.owner, token.field_index));
                        }
                    }
                    crate::tir::TirTag::Destructure => {
                        for token in tir.destructure_owner_tokens(r)? {
                            let Some(slot) = owners.get_mut(token.binding.index()) else {
                                return Err(format!(
                                    "TIR references unregistered owner binding {}",
                                    token.binding.raw()
                                ));
                            };
                            *slot = Some((token.owner, token.field_index));
                        }
                    }
                    _ => {}
                }
            }
            Some(owners)
        } else {
            None
        };
        for (index, place) in self.places.iter().enumerate() {
            let place_id = PlaceId(index as u32);
            let Some(binding) = place.binding_id() else {
                continue;
            };
            let Some(info) = tir.bindings().get(binding) else {
                return Err(format!(
                    "Flow references unregistered binding {}",
                    binding.raw()
                ));
            };
            if place.ty() != info.ty || place.name() != info.name {
                return Err(format!(
                    "Flow binding {} metadata does not match its typed body",
                    binding.raw()
                ));
            }
            if self.resolve(binding) != Some(place_id) {
                return Err(format!(
                    "Flow binding {} lookup does not match its place",
                    binding.raw()
                ));
            }
            let declaration_matches = match place {
                Place::Param { index, .. } => tir
                    .params
                    .get(*index as usize)
                    .is_some_and(|param| param.id == binding),
                Place::Local { decl, mutable, .. } => {
                    let view = tir.var_decl_view(decl.source());
                    view.id == binding && view.mutable == *mutable
                }
                Place::LoopVar { loop_inst, .. } => {
                    tir.for_range_view(loop_inst.source()).id == binding
                }
                Place::Token { inst, .. } => {
                    let Some((owner, expected_field)) = token_owners
                        .as_ref()
                        .and_then(|owners| owners.get(binding.index()).copied().flatten())
                    else {
                        return Err(format!(
                            "Flow binding {} does not match its typed body declaration",
                            binding.raw()
                        ));
                    };
                    let actual_field = match tir.inst(inst.source()).data {
                        crate::tir::TirData::FieldAccess { field_index, .. } => field_index,
                        _ => return Err("TIR owner token is not a field access".into()),
                    };
                    (owner, expected_field) == (inst.source(), actual_field)
                }
                Place::Temp { .. } | Place::View { .. } | Place::MatchResult { .. } => {
                    unreachable!("non-binding place filtered above")
                }
            };
            if !declaration_matches {
                return Err(format!(
                    "Flow binding {} does not match its typed body declaration",
                    binding.raw()
                ));
            }
        }
        self.validate_call_mutations(pool)?;
        Ok(())
    }

    /// Resolve a body-local binding to its distinct storage index.
    pub fn resolve(&self, binding: BindingId) -> Option<PlaceId> {
        self.binding_places.get(binding.index()).copied().flatten()
    }

    /// Build Flow, rejecting foreign layouts, invalid binding identities, and lexical uses.
    pub fn try_build(tir: &Tir, pool: &InternPool) -> Result<Flow, String> {
        tir.require_layout(pool)?;
        tir.require_bindings()?;
        let flow = build::build_flow(tir, pool)?;
        flow.require_available(pool)?;
        Ok(flow)
    }

    /// Build canonical Flow for trusted, well-formed post-sema TIR and its originating pool.
    pub fn build(tir: &Tir, pool: &InternPool) -> Flow {
        build::build_flow(tir, pool).expect("Flow requires valid binding identities and scopes")
    }

    /// Whether execution reaches the builder-supplied final `ReturnVoid`.
    pub fn has_implicit_fallthrough(&self) -> bool {
        self.implicit_fallthrough
            .is_some_and(|block| !self.blocks[block.0 as usize].unreachable)
    }

    /// Mutation places recorded by a call step.
    pub fn mutations(&self, facts: &StepFacts) -> impl Iterator<Item = PlaceId> + '_ {
        let range = facts.mutations.map(|r| r.as_range()).unwrap_or(0..0);
        self.extra[range].iter().copied().map(PlaceId)
    }

    /// This block's steps, in evaluation order. Step-less blocks (empty
    /// fallthroughs, dead continuations) return an empty slice.
    pub fn block_steps(&self, b: BlockId) -> &[Step] {
        let blk = &self.blocks[b.0 as usize];
        if blk.steps_len == 0 {
            return &[];
        }
        &self.steps[blk.steps_start as usize..(blk.steps_start + blk.steps_len) as usize]
    }

    /// The block's terminator.
    pub fn term(&self, b: BlockId) -> &Terminator {
        &self.terms[b.0 as usize]
    }

    /// Successor blocks (control-flow traversal).
    pub fn successors(&self, b: BlockId) -> &[BlockId] {
        let r = &self.succs[b.0 as usize];
        &self.edges[r.start as usize..r.end as usize]
    }

    /// Predecessor blocks (control-flow traversal).
    pub fn predecessors(&self, b: BlockId) -> &[BlockId] {
        let r = &self.preds[b.0 as usize];
        &self.redges[r.start as usize..r.end as usize]
    }

    /// The step evaluating `inst`, if it is an evaluated instruction.
    pub fn step_of(&self, inst: impl Into<ValueId>) -> Option<Step> {
        self.inst_meta
            .get(inst.into().index())
            .and_then(|m| m.step)
            .map(|i| self.steps[i as usize])
    }

    /// Facts for `inst`'s step.
    pub fn facts_of(&self, inst: impl Into<ValueId>) -> Option<&StepFacts> {
        self.inst_meta
            .get(inst.into().index())
            .and_then(|m| m.step)
            .map(|i| &self.steps[i as usize].facts)
    }

    /// The global step index evaluating `inst`, if it is a stepped
    /// instruction. The position within the step's block is
    /// `step_index_of(inst) - blocks[block].steps_start`.
    pub fn step_index_of(&self, inst: impl Into<ValueId>) -> Option<u32> {
        self.inst_meta.get(inst.into().index()).and_then(|m| m.step)
    }

    /// The block containing this instruction's step, if it is a step.
    pub fn step_block_of(&self, inst: impl Into<ValueId>) -> Option<BlockId> {
        self.inst_meta
            .get(inst.into().index())
            .and_then(|m| m.block)
            .map(BlockId)
    }

    /// The if/elif/else arm blocks of an `IfStmt`, in source order —
    /// recorded while lowering the cascade, never reconstructed.
    /// `then_block` is the then body; each `elif_blocks` entry is the
    /// block holding that elif's `Branch` (the condition block for a
    /// simple condition, the condition's join block when the condition
    /// is a match/`and`/`or`); the arm body is that block's `then_`
    /// successor. The final block covers BOTH the else body and the
    /// else-less fallthrough — the two are indistinguishable downstream
    /// (dead drops fire at its start in both cases).
    pub fn branch_arm_blocks(&self, if_inst: impl Into<ValueId>) -> BranchArms {
        self.branch_arms
            .get(&if_inst.into())
            .expect("IfStmt arm blocks recorded at build")
            .clone()
    }

    /// The `IfStmt` whose cascade's FIRST `Branch` terminates block `b`,
    /// if any. Recorded at build; a `Branch` without an entry here is a
    /// `BoolAnd`/`BoolOr` split (or an elif's branch) — consumers dispatch
    /// on context, never on the shape of `Terminator::Branch` alone.
    pub fn branch_if(&self, b: BlockId) -> Option<ValueId> {
        self.branch_if.get(&b).copied()
    }

    /// The structural instruction this block's terminator implements
    /// (the IfStmt/Match/loop/Return/… payload recorded at build), if the
    /// terminator carries one. `BoolAnd`/`BoolOr` splits, elif branches,
    /// loop tests and backedges carry no payload.
    pub fn term_payload(&self, b: BlockId) -> Option<ValueId> {
        self.term_payload.get(b.0 as usize).copied().flatten()
    }

    /// The block whose terminator carries this structural instruction
    /// (match/if/loop/return/…), if any.
    pub fn term_block_of(&self, inst: impl Into<ValueId>) -> Option<BlockId> {
        self.inst_meta
            .get(inst.into().index())
            .and_then(|m| m.term_block)
            .map(BlockId)
    }

    /// Global emission order stamp for an instruction (lower = earlier).
    pub fn order_of(&self, inst: impl Into<ValueId>) -> Option<u32> {
        self.inst_meta
            .get(inst.into().index())
            .and_then(|m| m.order)
    }

    /// The place a `VarDecl` declares.
    pub fn local_of_decl(&self, decl: impl Into<ValueId>) -> Option<PlaceId> {
        self.inst_meta
            .get(decl.into().index())
            .and_then(|m| m.local)
    }

    /// The anonymous temp place for a producing instruction.
    pub fn temp_of(&self, producer: impl Into<ValueId>) -> Option<PlaceId> {
        self.inst_meta
            .get(producer.into().index())
            .and_then(|m| m.temp)
    }

    /// The joined result place of a value `match`.
    pub fn match_result(&self, match_inst: impl Into<ValueId>) -> Option<PlaceId> {
        self.inst_meta
            .get(match_inst.into().index())
            .and_then(|m| m.match_result)
    }

    /// The induction-variable place of a `for` loop.
    pub fn loop_var(&self, loop_inst: impl Into<ValueId>) -> Option<PlaceId> {
        self.inst_meta
            .get(loop_inst.into().index())
            .and_then(|m| m.loop_var)
    }

    /// Every (match/destructure inst, its token places) pair — the
    /// build-time table behind [`Flow::token_places`]. Consumed by the
    /// ownership pass's one-time owner-place index.
    pub fn token_places_iter(&self) -> impl Iterator<Item = (ValueId, &[PlaceId])> + '_ {
        self.token_places
            .iter()
            .map(|(inst, places)| (*inst, &places[..]))
    }

    /// The by-move owner-token places adopted at a match/destructure
    /// instruction (arm order, binding order, non-`Copy` only).
    pub fn token_places(&self, inst: impl Into<ValueId>) -> &[PlaceId] {
        static EMPTY: [PlaceId; 0] = [];
        match self.token_places.get(&inst.into()) {
            Some(p) => &p[..],
            None => &EMPTY,
        }
    }

    /// Every write to a place, in emission order (storage lineage).
    pub fn place_writes(&self, place: PlaceId) -> &[ValueId] {
        let r = &self.place_write_ranges[place.0 as usize];
        &self.place_write_list[r.start as usize..r.end as usize]
    }

    /// The place table entry.
    pub fn place(&self, id: PlaceId) -> &Place {
        &self.places[id.0 as usize]
    }

    /// Blocks in the original forward propagation order, remapped explicitly
    /// when block IDs change.
    pub fn forward_order(&self) -> impl Iterator<Item = BlockId> + '_ {
        self.forward_order.iter().copied()
    }

    /// Debug-only structural validation of every Flow IR invariant; called
    /// once at the end of [`Flow::try_build`].
    #[cfg(debug_assertions)]
    fn validate(&self, tir: &Tir, pool: &InternPool) {
        invariants::validate_flow(self, tir, pool);
    }

    #[cfg(not(debug_assertions))]
    fn validate(&self, _tir: &Tir, _pool: &InternPool) {}
}

#[cfg(test)]
mod availability_tests;
#[cfg(test)]
mod availability_type_tests;
pub mod build;
#[cfg(test)]
mod call_tests;
pub mod fire_points;
#[cfg(debug_assertions)]
mod invariants;
#[cfg(test)]
mod match_tests;
#[cfg(test)]
mod rebuild_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod token_tests;
#[cfg(test)]
mod version_tests;
#[cfg(test)]
mod write_tests;
