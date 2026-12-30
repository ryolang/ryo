use std::collections::HashSet;

use super::{BlockId, Flow, Join, Place, Step, Terminator, ValueId};
use crate::tir::TirRef;
use crate::types::{InternPool, TypeId, TypeKind};

pub(super) struct Graph {
    pub successors: Vec<Vec<BlockId>>,
    pub predecessors: Vec<Vec<BlockId>>,
}

trait GraphView {
    fn len(&self) -> usize;
    fn successors(&self, block: BlockId) -> &[BlockId];
    fn predecessors(&self, block: BlockId) -> &[BlockId];
}

impl GraphView for Graph {
    fn len(&self) -> usize {
        self.successors.len()
    }

    fn successors(&self, block: BlockId) -> &[BlockId] {
        &self.successors[block.0 as usize]
    }

    fn predecessors(&self, block: BlockId) -> &[BlockId] {
        &self.predecessors[block.0 as usize]
    }
}

impl GraphView for Flow {
    fn len(&self) -> usize {
        self.blocks.len()
    }

    fn successors(&self, block: BlockId) -> &[BlockId] {
        Flow::successors(self, block)
    }

    fn predecessors(&self, block: BlockId) -> &[BlockId] {
        Flow::predecessors(self, block)
    }
}

fn block_count(flow: &Flow) -> Result<usize, String> {
    if flow.blocks.is_empty() || flow.entry.0 as usize >= flow.blocks.len() {
        return Err("Flow has no valid entry block".into());
    }
    if flow.terms.len() != flow.blocks.len() {
        return Err("Flow must have exactly one terminator per block".into());
    }
    Ok(flow.blocks.len())
}

fn target(flow: &Flow, id: BlockId) -> Result<BlockId, String> {
    if id.0 as usize >= flow.blocks.len() {
        return Err(format!("Flow edge target {id:?} is out of bounds"));
    }
    Ok(id)
}

pub(super) fn graph(flow: &Flow) -> Result<Graph, String> {
    let count = block_count(flow)?;
    let mut successors = Vec::with_capacity(count);
    for term in &flow.terms {
        let mut edges = Vec::new();
        match *term {
            Terminator::Goto { target: id }
            | Terminator::Break { target: id }
            | Terminator::Continue { target: id }
            | Terminator::Backedge { to: id, .. } => edges.push(target(flow, id)?),
            Terminator::Branch { then_, else_, .. } => {
                edges.push(target(flow, then_)?);
                edges.push(target(flow, else_)?);
            }
            Terminator::Switch { arms, join, .. } => {
                let range = arms
                    .try_as_range()
                    .ok_or_else(|| "Flow switch arm range overflows".to_string())?;
                let words = flow
                    .extra
                    .get(range)
                    .ok_or_else(|| "Flow switch arm range is out of bounds".to_string())?;
                for &arm in words {
                    edges.push(target(flow, BlockId(arm))?);
                }
                if let Some(join) = join {
                    target(flow, join)?;
                }
            }
            Terminator::While { header, .. } | Terminator::For { header, .. } => {
                edges.push(target(flow, header)?);
            }
            Terminator::WhileTest { body, exit, .. } | Terminator::ForTest { body, exit, .. } => {
                edges.push(target(flow, body)?);
                edges.push(target(flow, exit)?);
            }
            Terminator::Call { .. }
            | Terminator::Return { .. }
            | Terminator::ReturnVoid
            | Terminator::Unreachable => {}
        }
        successors.push(edges);
    }
    let mut predecessors = vec![Vec::new(); count];
    for (source, edges) in successors.iter().enumerate() {
        for &target in edges {
            predecessors[target.0 as usize].push(BlockId(source as u32));
        }
    }
    Ok(Graph {
        successors,
        predecessors,
    })
}

pub(super) fn refresh_graph(flow: &mut Flow) -> Result<(), String> {
    let graph = graph(flow)?;
    flow.succs.clear();
    flow.edges.clear();
    for edges in &graph.successors {
        let start = flow.edges.len() as u32;
        flow.edges.extend(edges);
        flow.succs.push(start..flow.edges.len() as u32);
    }
    flow.preds.clear();
    flow.redges.clear();
    for edges in &graph.predecessors {
        let start = flow.redges.len() as u32;
        flow.redges.extend(edges);
        flow.preds.push(start..flow.redges.len() as u32);
    }
    Ok(())
}

impl Flow {
    pub(crate) fn rebuild_derived(&mut self) -> Result<(), String> {
        refresh_graph(self)?;
        self.rebuild_derived_from_current_graph()
    }

    pub(super) fn rebuild_derived_from_current_graph(&mut self) -> Result<(), String> {
        self.rebuild_instruction_locations()?;
        self.uses = self.build_use_table()?;
        self.rebuild_step_facts()?;
        validate_write_declarations(self)?;
        self.rebuild_place_writes()?;
        Ok(())
    }

    fn rebuild_instruction_locations(&mut self) -> Result<(), String> {
        for meta in &mut self.inst_meta {
            meta.step = None;
            meta.block = None;
            meta.term_block = None;
        }
        for (index, step) in self.steps.iter().enumerate() {
            let value = step.inst;
            let meta = self
                .inst_meta
                .get_mut(value.index())
                .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
            if meta.step.replace(index as u32).is_some() {
                return Err(format!("Flow value {value:?} has multiple step locations"));
            }
        }
        for (index, header) in self.blocks.iter().enumerate() {
            if header.steps_len == 0 {
                continue;
            }
            let start = header.steps_start as usize;
            let end = start
                .checked_add(header.steps_len as usize)
                .ok_or_else(|| "Flow step range overflows".to_string())?;
            if end > self.steps.len() {
                return Err(format!(
                    "Flow block {:?} has an invalid step range",
                    BlockId(index as u32)
                ));
            }
            for step in start..end {
                let value = self.steps[step].inst;
                let meta = self
                    .inst_meta
                    .get_mut(value.index())
                    .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
                if meta.block.replace(index as u32).is_some() {
                    return Err(format!("Flow value {value:?} has multiple block locations"));
                }
            }
        }
        for (index, meta) in self.inst_meta.iter().enumerate() {
            if meta.step.is_some() && meta.block.is_none() {
                return Err(format!(
                    "Flow step {:?} has no containing block",
                    ValueId::from_raw(index as u32)
                ));
            }
        }
        if self.term_payload.len() != self.blocks.len() {
            return Err("Flow terminator payload metadata has the wrong length".into());
        }
        for (block, payload) in self.term_payload.iter().copied().enumerate() {
            let Some(value) = payload else {
                continue;
            };
            let meta = self
                .inst_meta
                .get_mut(value.index())
                .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
            if meta.term_block.replace(block as u32).is_some() {
                return Err(format!(
                    "Flow value {value:?} has multiple terminator locations"
                ));
            }
        }
        Ok(())
    }
}

fn validate_write_declarations(flow: &Flow) -> Result<(), String> {
    let mut dominator_state = None;
    for step in &flow.steps {
        let Some(write) = step.facts.write else {
            continue;
        };
        let Some(write_block) = flow.step_block_of(step.inst) else {
            return Err(format!(
                "Flow write {:?} has no containing block",
                step.inst
            ));
        };
        let init_mismatch = write.kind == super::WriteKind::Init
            && matches!(flow.place(write.place), Place::Local { decl, .. } if *decl != step.inst);
        let declaration = match flow.place(write.place) {
            Place::Param { .. } => continue,
            Place::Local { decl, .. } | Place::Token { inst: decl, .. } => *decl,
            Place::LoopVar { loop_inst, .. } => *loop_inst,
            Place::Temp { .. } | Place::MatchResult { .. } | Place::View { .. } => continue,
        };
        let declaration_block = flow
            .step_block_of(declaration)
            .or_else(|| flow.term_block_of(declaration));
        let ordered_in_block = declaration_block == Some(write_block)
            && flow.order_of(declaration).unwrap_or(u32::MAX)
                <= flow.order_of(step.inst).unwrap_or(0);
        if !init_mismatch && ordered_in_block {
            continue;
        }
        if dominator_state.is_none() {
            dominator_state = Some(dominators(flow, flow.entry)?);
        }
        let dominators = dominator_state.as_ref().expect("dominators initialized");
        if !dominators.reachable[write_block.0 as usize] {
            continue;
        }
        if init_mismatch {
            let Place::Local { decl, .. } = flow.place(write.place) else {
                unreachable!("init mismatch requires a local declaration")
            };
            return Err(format!(
                "Flow declaration {:?} does not match home declaration {decl:?}",
                step.inst
            ));
        }
        if declaration_block.is_none_or(|declaration_block| {
            !dominators.reachable[declaration_block.0 as usize]
                || !dominators.contains(declaration_block, write_block)
                || (declaration_block == write_block && !ordered_in_block)
        }) {
            return Err(format!(
                "Flow write target declaration {declaration:?} does not dominate {:?}",
                step.inst
            ));
        }
    }
    Ok(())
}

fn steps_for(flow: &Flow, block: BlockId) -> Result<&[Step], String> {
    let header = &flow.blocks[block.0 as usize];
    if header.steps_len == 0 {
        return Ok(&[]);
    }
    let start = header.steps_start as usize;
    let end = start
        .checked_add(header.steps_len as usize)
        .ok_or_else(|| "Flow step range overflows".to_string())?;
    flow.steps
        .get(start..end)
        .ok_or_else(|| format!("Flow block {block:?} has an invalid step range"))
}

fn arguments<'a>(flow: &'a Flow, join: &Join) -> Result<&'a [super::JoinArg], String> {
    let start = join.args.start as usize;
    let end = join.args.end as usize;
    flow.join_args
        .get(start..end)
        .ok_or_else(|| "Flow join argument range is out of bounds".into())
}

fn require_short_circuit_conditions(flow: &Flow, reachable: &[bool]) -> Result<(), String> {
    for join in &flow.joins {
        if reachable
            .get(join.target.0 as usize)
            .is_some_and(|reachable| !*reachable)
        {
            continue;
        }
        let inst = flow
            .values
            .get(join.result)
            .ok_or_else(|| format!("Flow join result {:?} has no operation", join.result))?;
        if !matches!(
            inst.tag,
            crate::tir::TirTag::BoolAnd | crate::tir::TirTag::BoolOr
        ) {
            continue;
        }
        let crate::tir::TirData::BinOp { lhs, rhs } = inst.data else {
            return Err("Flow logical join has no lhs operand".into());
        };
        let args = arguments(flow, join)?;
        let Some(first) = args.first() else {
            return Err("Flow logical join has no short-circuit argument".into());
        };
        let source = flow.terms.get(first.source.0 as usize).ok_or_else(|| {
            format!(
                "Flow short-circuit join source {:?} is out of bounds",
                first.source
            )
        })?;
        let Terminator::Branch { cond, .. } = source else {
            return Err("Flow logical join source is not a branch".into());
        };
        if *cond != lhs || first.value != lhs {
            return Err("Flow short-circuit condition or argument does not match join lhs".into());
        }
        if args.get(1).is_some_and(|argument| argument.value != rhs) {
            return Err("Flow short-circuit join argument does not match rhs".into());
        }
    }
    Ok(())
}

struct Dominators {
    first: Vec<usize>,
    last: Vec<usize>,
    reachable: Vec<bool>,
}

impl Dominators {
    fn contains(&self, dominator: BlockId, block: BlockId) -> bool {
        let dominator = dominator.0 as usize;
        let block = block.0 as usize;
        self.first[dominator] <= self.first[block] && self.last[block] <= self.last[dominator]
    }
}

fn reverse_postorder<G: GraphView>(graph: &G, entry: BlockId) -> Vec<BlockId> {
    let mut seen = vec![false; graph.len()];
    let mut postorder = Vec::new();
    let mut stack = vec![(entry, 0usize)];
    seen[entry.0 as usize] = true;
    while let Some((block, next)) = stack.last_mut() {
        if *next < graph.successors(*block).len() {
            let successor = graph.successors(*block)[*next];
            *next += 1;
            if !seen[successor.0 as usize] {
                seen[successor.0 as usize] = true;
                stack.push((successor, 0));
            }
        } else {
            postorder.push(*block);
            stack.pop();
        }
    }
    postorder.reverse();
    postorder
}

fn intersect(
    mut first: BlockId,
    mut second: BlockId,
    idom: &[BlockId],
    order: &[usize],
) -> BlockId {
    while first != second {
        while order[first.0 as usize] > order[second.0 as usize] {
            first = idom[first.0 as usize];
        }
        while order[second.0 as usize] > order[first.0 as usize] {
            second = idom[second.0 as usize];
        }
    }
    first
}

fn dominators<G: GraphView>(graph: &G, entry: BlockId) -> Result<Dominators, String> {
    let count = graph.len();
    let rpo = reverse_postorder(graph, entry);
    let mut order = vec![usize::MAX; count];
    let mut reachable = vec![false; count];
    for (index, block) in rpo.iter().enumerate() {
        order[block.0 as usize] = index;
        reachable[block.0 as usize] = true;
    }
    let mut idom = vec![BlockId::NONE; count];
    idom[entry.0 as usize] = entry;
    loop {
        let mut changed = false;
        for &block in rpo.iter().skip(1) {
            let index = block.0 as usize;
            let mut new_idom = BlockId::NONE;
            for &pred in graph.predecessors(block) {
                if idom[pred.0 as usize] == BlockId::NONE {
                    continue;
                }
                new_idom = if new_idom == BlockId::NONE {
                    pred
                } else {
                    intersect(pred, new_idom, &idom, &order)
                };
            }
            if new_idom == BlockId::NONE {
                return Err(format!("Flow block {block:?} has no immediate dominator"));
            }
            if idom[index] != new_idom {
                idom[index] = new_idom;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut children = vec![Vec::new(); count];
    for &block in rpo.iter().skip(1) {
        let index = block.0 as usize;
        children[idom[index].0 as usize].push(block);
    }
    let mut first = vec![usize::MAX; count];
    let mut last = vec![usize::MAX; count];
    let mut time = 0usize;
    let mut stack = vec![(entry, false)];
    while let Some((block, exit)) = stack.pop() {
        let index = block.0 as usize;
        if exit {
            last[index] = time;
            time += 1;
            continue;
        }
        first[index] = time;
        time += 1;
        stack.push((block, true));
        for &child in children[index].iter().rev() {
            stack.push((child, false));
        }
    }
    Ok(Dominators {
        first,
        last,
        reachable,
    })
}

#[derive(Clone, Copy)]
struct Production {
    block: BlockId,
    step: u32,
    at_entry: bool,
}

fn complete_at(
    productions: &mut [Option<Production>],
    dominators: &Dominators,
    value: ValueId,
    block: BlockId,
) -> Result<(), String> {
    if !dominators.reachable[block.0 as usize] {
        return Ok(());
    }
    if value.is_param() {
        return Err(format!("Flow structural result {value:?} is a parameter"));
    }
    let slot = productions
        .get_mut(value.index())
        .ok_or_else(|| format!("Flow structural result {value:?} has no operation"))?;
    if slot.is_some() {
        return Ok(());
    }
    *slot = Some(Production {
        block,
        step: 0,
        at_entry: true,
    });
    Ok(())
}

fn productions(flow: &Flow, dominators: &Dominators) -> Result<Vec<Option<Production>>, String> {
    let mut productions = vec![None; flow.values.instructions.len()];
    for join in &flow.joins {
        let index = join.target.0 as usize;
        if index >= flow.blocks.len() {
            return Err(format!(
                "Flow join target {:?} is out of bounds",
                join.target
            ));
        }
        if !dominators.reachable[index] {
            continue;
        }
        if join.result.is_param() {
            return Err(format!("Flow join result {:?} is a parameter", join.result));
        }
        let slot = productions
            .get_mut(join.result.index())
            .ok_or_else(|| format!("Flow join result {:?} has no operation", join.result))?;
        if slot.is_some() {
            return Err(format!(
                "Flow value {:?} is produced more than once",
                join.result
            ));
        }
        *slot = Some(Production {
            block: join.target,
            step: 0,
            at_entry: true,
        });
    }
    for term in &flow.terms {
        match *term {
            Terminator::Switch {
                match_inst,
                join: Some(join),
                ..
            } => complete_at(&mut productions, dominators, match_inst, join)?,
            Terminator::WhileTest {
                loop_inst, exit, ..
            }
            | Terminator::ForTest {
                loop_inst, exit, ..
            } => complete_at(&mut productions, dominators, loop_inst, exit)?,
            _ => {}
        }
    }
    for (if_inst, arms) in &flow.branch_arms {
        complete_at(&mut productions, dominators, *if_inst, arms.join)?;
    }
    for (index, reachable) in dominators.reachable.iter().enumerate() {
        if !reachable {
            continue;
        }
        let block = BlockId(index as u32);
        for (position, step) in steps_for(flow, block)?.iter().enumerate() {
            let value = step.inst;
            if value.is_param() {
                return Err(format!("Flow parameter {value:?} has a producing step"));
            }
            let slot = productions
                .get_mut(value.index())
                .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
            if matches!(*slot, Some(Production { at_entry: true, block: producer, .. }) if producer == block)
            {
                if position != 0 {
                    return Err(format!(
                        "Flow join result {value:?} must be marked at block entry"
                    ));
                }
                continue;
            }
            if slot.is_some() {
                return Err(format!("Flow value {value:?} is produced more than once"));
            }
            *slot = Some(Production {
                block,
                step: position as u32,
                at_entry: false,
            });
        }
    }
    Ok(productions)
}

pub(super) fn value_type(flow: &Flow, value: ValueId) -> Result<TypeId, String> {
    if let Some(index) = value.as_param_index() {
        return flow
            .places
            .iter()
            .find_map(|place| match place {
                super::Place::Param {
                    index: candidate,
                    ty,
                    ..
                } if *candidate == index => Some(*ty),
                _ => None,
            })
            .ok_or_else(|| format!("Flow parameter index {index} is out of bounds"));
    }
    flow.values
        .get(value)
        .map(|inst| inst.ty)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))
}

fn field_value_compatible(pool: &InternPool, expected: TypeId, actual: TypeId) -> bool {
    pool.is_error(expected) || pool.is_error(actual) || pool.compatible(actual, expected)
}

fn require_write_types(flow: &Flow, pool: &InternPool, value: ValueId) -> Result<(), String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
    let crate::tir::TirData::Extra(range) = inst.data else {
        return Ok(());
    };
    let (expected_ty, value_index) = match inst.tag {
        crate::tir::TirTag::VarDecl
        | crate::tir::TirTag::Assign
        | crate::tir::TirTag::CompoundAssign => {
            let binding = flow
                .values
                .extra_binding_at(range, 0)
                .ok_or_else(|| format!("Flow write {value:?} has no binding"))?;
            let expected = flow
                .binding_types
                .get(binding.index())
                .copied()
                .ok_or_else(|| format!("Flow write {value:?} has an unknown binding"))?;
            let value_index = if inst.tag == crate::tir::TirTag::Assign {
                1
            } else {
                2
            };
            (expected, value_index)
        }
        crate::tir::TirTag::FieldAssign | crate::tir::TirTag::CompoundFieldAssign => {
            let target = flow
                .values
                .extra_value_at(range, 0)
                .ok_or_else(|| format!("Flow field write {value:?} has no target"))?;
            let target_inst = flow
                .values
                .get(target)
                .ok_or_else(|| format!("Flow field write {value:?} has no target operation"))?;
            if !matches!(target_inst.data, crate::tir::TirData::FieldAccess { .. }) {
                return Err(format!("Flow field write {value:?} has an invalid target"));
            }
            let value_index = if inst.tag == crate::tir::TirTag::FieldAssign {
                1
            } else {
                2
            };
            (target_inst.ty, value_index)
        }
        _ => return Ok(()),
    };
    let written = flow
        .values
        .extra_value_at(range, value_index)
        .ok_or_else(|| format!("Flow write {value:?} has no value operand"))?;
    let actual_ty = value_type(flow, written)?;
    if !field_value_compatible(pool, expected_ty, actual_ty) {
        return Err(format!(
            "Flow write {value:?} has value type {actual_ty:?}, expected {expected_ty:?}"
        ));
    }
    Ok(())
}

fn require_aggregate_types(flow: &Flow, pool: &InternPool, value: ValueId) -> Result<(), String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
    let crate::tir::TirData::Extra(range) = inst.data else {
        return Ok(());
    };
    let words = flow.values.extra_words(range)?;
    match inst.tag {
        crate::tir::TirTag::StructLit => {
            let view = crate::tir::struct_lit_extra::try_decode(words)
                .ok_or_else(|| format!("Flow struct {value:?} has a malformed payload"))?;
            if pool.is_error(inst.ty) {
                return Ok(());
            }
            if view.ty != inst.ty {
                return Err(format!(
                    "Flow struct {value:?} has encoded type {:?}, expected {:?}",
                    view.ty, inst.ty
                ));
            }
            if !matches!(pool.kind(view.ty), TypeKind::Struct | TypeKind::AnonStruct) {
                return Err(format!("Flow struct {value:?} has a non-struct type"));
            }
            let layout = pool.struct_view(view.ty);
            if view.fields().len() != layout.fields.len() {
                return Err(format!("Flow struct {value:?} does not cover every field"));
            }
            for (index, field_value) in view.fields() {
                let Some(field) = layout.fields.get(index as usize) else {
                    return Err(format!("Flow struct {value:?} has invalid field {index}"));
                };
                let actual = value_type(flow, ValueId::from_tir(field_value))?;
                if !field_value_compatible(pool, field.ty, actual) {
                    return Err(format!(
                        "Flow struct {value:?} field {index} has type {actual:?}, expected {:?}",
                        field.ty
                    ));
                }
            }
        }
        crate::tir::TirTag::EnumLit => {
            let view = crate::tir::enum_lit_extra::try_decode::<ValueId>(words)
                .ok_or_else(|| format!("Flow enum {value:?} has a malformed payload"))?;
            if pool.is_error(inst.ty) {
                return Ok(());
            }
            if view.ty != inst.ty {
                return Err(format!(
                    "Flow enum {value:?} has encoded type {:?}, expected {:?}",
                    view.ty, inst.ty
                ));
            }
            if !matches!(
                pool.kind(view.ty),
                TypeKind::Enum
                    | TypeKind::DeclaredError
                    | TypeKind::ErrorSet
                    | TypeKind::ErrorUnion
            ) {
                return Err(format!("Flow enum {value:?} has a non-enum type"));
            }
            let variant = pool
                .enum_view(view.ty)
                .variants()
                .nth(view.variant_index as usize)
                .ok_or_else(|| format!("Flow enum {value:?} has an invalid variant"))?;
            let mut seen = HashSet::new();
            for (index, field_value) in view.fields() {
                if index == crate::tir::enum_lit_extra::ORPHANED_FIELD {
                    continue;
                }
                let Some(field) = variant.fields.get(index as usize) else {
                    return Err(format!("Flow enum {value:?} has invalid field {index}"));
                };
                if !seen.insert(index) {
                    return Err(format!("Flow enum {value:?} repeats field {index}"));
                }
                let actual = value_type(flow, field_value)?;
                if !field_value_compatible(pool, field.ty, actual) {
                    return Err(format!(
                        "Flow enum {value:?} field {index} has type {actual:?}, expected {:?}",
                        field.ty
                    ));
                }
            }
            if seen.len() != variant.fields.len() {
                return Err(format!(
                    "Flow enum {value:?} does not cover every payload field"
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn require_value_binding(flow: &Flow, value: ValueId) -> Result<(), String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
    let crate::tir::TirData::Var(binding) = inst.data else {
        return Ok(());
    };
    let Some(binding_ty) = flow.binding_types.get(binding.index()) else {
        return Err(format!(
            "Flow value {value:?} references unknown binding {}",
            binding.raw()
        ));
    };
    if *binding_ty != inst.ty {
        return Err(format!(
            "Flow value {value:?} has type {:?}, but binding {} has type {binding_ty:?}",
            inst.ty,
            binding.raw()
        ));
    }
    Ok(())
}

fn require_slice_types(flow: &Flow, pool: &InternPool, value: ValueId) -> Result<(), String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
    let crate::tir::TirData::Slice {
        base, start, end, ..
    } = inst.data
    else {
        return Ok(());
    };
    let base_ty = value_type(flow, base)?;
    if !pool.is_error(base_ty) && !pool.is_error(inst.ty) {
        let valid = ((base_ty == pool.str_() || base_ty == pool.str_view())
            && inst.ty == pool.str_view())
            || ((base_ty == pool.bytes() || base_ty == pool.bytes_view())
                && inst.ty == pool.bytes_view());
        if !valid {
            return Err(format!(
                "Flow slice base and result types are incompatible: {base_ty:?} -> {:?}",
                inst.ty
            ));
        }
    }
    for (label, bound) in [("start", start), ("end", end)] {
        let Some(bound) = bound else {
            continue;
        };
        let bound_ty = value_type(flow, bound)?;
        if bound_ty != pool.int() && !pool.is_error(bound_ty) {
            return Err(format!(
                "Flow slice {label} bound has type {bound_ty:?}, expected int"
            ));
        }
    }
    Ok(())
}

fn require_unary_types(flow: &Flow, pool: &InternPool, value: ValueId) -> Result<(), String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
    let crate::tir::TirData::UnOp(operand) = inst.data else {
        return Ok(());
    };
    let operand_ty = value_type(flow, operand)?;
    if pool.is_error(operand_ty) || pool.is_error(inst.ty) {
        return Ok(());
    }
    let valid = match inst.tag {
        crate::tir::TirTag::INeg => operand_ty == pool.int() && inst.ty == pool.int(),
        crate::tir::TirTag::FNeg => operand_ty == pool.float() && inst.ty == pool.float(),
        crate::tir::TirTag::BoolNot => operand_ty == pool.bool_() && inst.ty == pool.bool_(),
        crate::tir::TirTag::StrLen => {
            matches!(
                pool.kind(operand_ty),
                TypeKind::Str | TypeKind::Bytes | TypeKind::View(_)
            ) && inst.ty == pool.int()
        }
        crate::tir::TirTag::ToView => {
            pool.owner_view(operand_ty) == Some(inst.ty)
                || ((operand_ty == pool.str_() || operand_ty == pool.str_view())
                    && inst.ty == pool.bytes_view())
        }
        crate::tir::TirTag::ViewAsOwner => pool.view_owner(operand_ty) == Some(inst.ty),
        crate::tir::TirTag::DebugRepr => {
            matches!(
                pool.kind(operand_ty),
                TypeKind::Int
                    | TypeKind::Float
                    | TypeKind::Bool
                    | TypeKind::Struct
                    | TypeKind::AnonStruct
                    | TypeKind::Enum
                    | TypeKind::DeclaredError
                    | TypeKind::ErrorSet
                    | TypeKind::ErrorUnion
            ) && inst.ty == pool.str_()
        }
        crate::tir::TirTag::ErrorMessage => {
            matches!(
                pool.kind(operand_ty),
                TypeKind::DeclaredError | TypeKind::ErrorSet
            ) && inst.ty == pool.str_()
        }
        crate::tir::TirTag::ExprStmt => inst.ty == pool.void(),
        crate::tir::TirTag::ErrorUnionCoerce => {
            let target_kind = pool.kind(inst.ty);
            if !matches!(
                target_kind,
                TypeKind::ErrorUnion | TypeKind::InferredErrorUnion
            ) {
                return Err(format!(
                    "Flow value {value:?} has non-union coercion result type {:?}",
                    inst.ty
                ));
            }
            let target = pool.error_union_view(inst.ty);
            let target_members = pool.error_set_view(target.error_set).members;
            let target_inferred = target_kind == TypeKind::InferredErrorUnion;
            let subset = |members: &[TypeId]| {
                target_inferred || members.iter().all(|member| target_members.contains(member))
            };
            match pool.kind(operand_ty) {
                TypeKind::DeclaredError | TypeKind::ErrorSet => {
                    let members = pool.error_set_view(operand_ty).members;
                    subset(&members)
                }
                TypeKind::ErrorUnion | TypeKind::InferredErrorUnion => {
                    let source = pool.error_union_view(operand_ty);
                    let members = pool.error_set_view(source.error_set).members;
                    pool.compatible(source.success, target.success) && subset(&members)
                }
                _ => pool.compatible(operand_ty, target.success),
            }
        }
        _ => return Ok(()),
    };
    if !valid {
        return Err(format!(
            "Flow value {value:?} has operand or result types incompatible with {:?}: {operand_ty:?} -> {:?}",
            inst.tag, inst.ty
        ));
    }
    Ok(())
}

fn require_binary_types(flow: &Flow, pool: &InternPool, value: ValueId) -> Result<(), String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
    let crate::tir::TirData::BinOp { lhs, rhs } = inst.data else {
        return Ok(());
    };
    let lhs_ty = value_type(flow, lhs)?;
    let rhs_ty = value_type(flow, rhs)?;
    if pool.is_error(lhs_ty) || pool.is_error(rhs_ty) || pool.is_error(inst.ty) {
        return Ok(());
    }
    let int = pool.int();
    let float = pool.float();
    let bool_ = pool.bool_();
    let str_ = pool.str_();
    let str_view = pool.str_view();
    let bytes = pool.bytes();
    let bytes_view = pool.bytes_view();
    let str_like = |ty| ty == str_ || ty == str_view;
    let bytes_like = |ty| ty == bytes || ty == bytes_view;
    use crate::tir::TirTag as Tag;
    let valid = match inst.tag {
        Tag::IAdd | Tag::ISub | Tag::IMul | Tag::ISDiv | Tag::IMod => {
            lhs_ty == int && rhs_ty == int && inst.ty == int
        }
        Tag::ICmpEq | Tag::ICmpNe => {
            (lhs_ty == int || lhs_ty == bool_) && lhs_ty == rhs_ty && inst.ty == bool_
        }
        Tag::ICmpLt | Tag::ICmpLe | Tag::ICmpGt | Tag::ICmpGe => {
            lhs_ty == int && rhs_ty == int && inst.ty == bool_
        }
        Tag::FAdd | Tag::FSub | Tag::FMul | Tag::FDiv => {
            lhs_ty == float && rhs_ty == float && inst.ty == float
        }
        Tag::FCmpEq | Tag::FCmpNe | Tag::FCmpLt | Tag::FCmpLe | Tag::FCmpGt | Tag::FCmpGe => {
            lhs_ty == float && rhs_ty == float && inst.ty == bool_
        }
        Tag::StrConcat => lhs_ty == str_ && rhs_ty == str_ && inst.ty == str_,
        Tag::StrCmpEq | Tag::StrCmpNe => str_like(lhs_ty) && str_like(rhs_ty) && inst.ty == bool_,
        Tag::BytesConcat => lhs_ty == bytes && rhs_ty == bytes && inst.ty == bytes,
        Tag::BytesCmpEq | Tag::BytesCmpNe => {
            bytes_like(lhs_ty) && bytes_like(rhs_ty) && inst.ty == bool_
        }
        Tag::BytesIndex => bytes_like(lhs_ty) && rhs_ty == int && inst.ty == int,
        Tag::StructEq | Tag::StructNe => {
            let eq_capable = match pool.kind(lhs_ty) {
                TypeKind::Struct => pool.struct_view(lhs_ty).is_eq(),
                TypeKind::AnonStruct => pool.is_eq_capable(lhs_ty),
                _ => false,
            };
            eq_capable && pool.compatible(lhs_ty, rhs_ty) && inst.ty == bool_
        }
        Tag::EnumEq | Tag::EnumNe => {
            pool.kind(lhs_ty) == TypeKind::Enum
                && pool.enum_view(lhs_ty).is_eq()
                && pool.compatible(lhs_ty, rhs_ty)
                && inst.ty == bool_
        }
        Tag::BoolAnd | Tag::BoolOr => lhs_ty == bool_ && rhs_ty == bool_ && inst.ty == bool_,
        _ => return Ok(()),
    };
    if !valid {
        return Err(format!(
            "Flow value {value:?} has operand or result types incompatible with {:?}: {lhs_ty:?}, {rhs_ty:?} -> {:?}",
            inst.tag, inst.ty
        ));
    }
    Ok(())
}

fn require_projection(
    flow: &Flow,
    pool: &InternPool,
    value: ValueId,
    object: ValueId,
    field_index: u32,
) -> Result<(), String> {
    let object_ty = value_type(flow, object)?;
    let result_ty = value_type(flow, value)?;
    if pool.is_error(object_ty) || pool.is_error(result_ty) {
        return Ok(());
    }
    let index = field_index as usize;
    let valid = match pool.kind(object_ty) {
        TypeKind::Struct | TypeKind::AnonStruct => pool
            .struct_view(object_ty)
            .fields
            .get(index)
            .is_some_and(|field| pool.compatible(result_ty, field.ty)),
        TypeKind::Enum | TypeKind::DeclaredError | TypeKind::ErrorSet | TypeKind::ErrorUnion => {
            pool.enum_view(object_ty).variants().any(|variant| {
                variant
                    .fields
                    .get(index)
                    .is_some_and(|field| pool.compatible(result_ty, field.ty))
            })
        }
        _ => {
            return Err(format!(
                "Flow field projection on {object_ty:?} has no fields"
            ));
        }
    };
    if !valid {
        return Err(format!(
            "Flow field projection {field_index} is invalid for {object_ty:?}"
        ));
    }
    Ok(())
}

fn token_inst(
    flow: &Flow,
    place: super::PlaceId,
) -> Result<(ValueId, &crate::tir::TypedInst<ValueId>), String> {
    let super::Place::Token { inst, .. } = flow.place(place) else {
        return Err("Flow owner token place is not a token".into());
    };
    let operation = flow
        .values
        .get(*inst)
        .ok_or_else(|| format!("Flow owner token {inst:?} has no operation"))?;
    Ok((*inst, operation))
}

fn require_match_binding_layouts(
    flow: &Flow,
    pool: &InternPool,
    view: &crate::tir::MatchView<'_, ValueId>,
    scrutinee_ty: TypeId,
) -> Result<(), String> {
    for arm in view.arms() {
        if matches!(arm.discriminant, crate::tir::Discriminant::Variant(_))
            && !pool.is_error(scrutinee_ty)
            && !matches!(
                pool.kind(scrutinee_ty),
                TypeKind::Enum
                    | TypeKind::DeclaredError
                    | TypeKind::ErrorSet
                    | TypeKind::ErrorUnion
            )
        {
            return Err("Flow match variant has a non-enum scrutinee".into());
        }
        for binding in arm.bindings() {
            let Some(registered_ty) = flow.binding_types.get(binding.id.index()) else {
                return Err("Flow match binding has no registration".into());
            };
            if !pool.compatible(*registered_ty, binding.ty) {
                return Err("Flow match binding type does not match its registration".into());
            }
            if pool.is_error(binding.ty) || pool.is_error(scrutinee_ty) {
                continue;
            }
            match arm.discriminant {
                crate::tir::Discriminant::Variant(index) => {
                    let variant = pool
                        .enum_view(scrutinee_ty)
                        .variants()
                        .nth(index as usize)
                        .ok_or_else(|| "Flow match binding has an invalid variant".to_string())?;
                    let field = variant
                        .fields
                        .get(binding.field_index as usize)
                        .ok_or_else(|| "Flow match binding has an invalid field".to_string())?;
                    if !pool.compatible(binding.ty, field.ty) {
                        return Err("Flow match binding has an incompatible type".into());
                    }
                }
                crate::tir::Discriminant::Wildcard => {
                    let valid = match pool.kind(scrutinee_ty) {
                        TypeKind::Struct | TypeKind::AnonStruct => pool
                            .struct_view(scrutinee_ty)
                            .fields
                            .get(binding.field_index as usize)
                            .is_some_and(|field| pool.compatible(binding.ty, field.ty)),
                        _ => return Err("Flow match binding has no payload fields".into()),
                    };
                    if !valid {
                        return Err("Flow match binding has an incompatible type".into());
                    }
                }
                _ => return Err("Flow match binding has no payload fields".into()),
            }
        }
    }
    Ok(())
}

fn require_match_tokens(
    flow: &Flow,
    pool: &InternPool,
    match_inst: ValueId,
    places: &[super::PlaceId],
) -> Result<(), String> {
    let view = flow.values.try_match_view(match_inst)?;
    let scrutinee_ty = value_type(flow, view.scrutinee)?;
    require_match_binding_layouts(flow, pool, &view, scrutinee_ty)?;
    let mut tokens = places.iter();
    for arm in view.arms() {
        for binding in arm.bindings().filter(|binding| !pool.is_copy(binding.ty)) {
            let Some(place) = tokens.next() else {
                return Err("Flow match has too few owner tokens".into());
            };
            let (token_id, inst) = token_inst(flow, *place)?;
            let crate::tir::TirData::FieldAccess {
                object,
                field_index,
            } = inst.data
            else {
                return Err("Flow match owner token is not a field access".into());
            };
            if object != view.scrutinee || field_index != binding.field_index {
                return Err("Flow match owner token has the wrong receiver or field".into());
            }
            if flow.place(*place).binding_id() != Some(binding.id) {
                return Err("Flow match owner token has the wrong binding".into());
            }
            if !pool.compatible(inst.ty, binding.ty) {
                return Err("Flow match owner token has an incompatible binding type".into());
            }
            match arm.discriminant {
                crate::tir::Discriminant::Variant(index) => {
                    let variant = pool
                        .enum_view(scrutinee_ty)
                        .variants()
                        .nth(index as usize)
                        .ok_or_else(|| {
                            "Flow match owner token has an invalid variant".to_string()
                        })?;
                    let field = variant
                        .fields
                        .get(binding.field_index as usize)
                        .ok_or_else(|| {
                            "Flow match owner token has an invalid payload field".to_string()
                        })?;
                    if !pool.compatible(inst.ty, field.ty) {
                        return Err(
                            "Flow match owner token has an incompatible payload type".into()
                        );
                    }
                }
                crate::tir::Discriminant::Wildcard => {
                    require_projection(flow, pool, token_id, view.scrutinee, field_index)?;
                }
                _ => return Err("Flow match owner token has no payload fields".into()),
            }
        }
    }
    if tokens.next().is_some() {
        return Err("Flow match has too many owner tokens".into());
    }
    Ok(())
}

fn require_destructure_tokens(
    flow: &Flow,
    pool: &InternPool,
    destructure: ValueId,
    places: &[super::PlaceId],
) -> Result<(), String> {
    let inst = flow
        .values
        .get(destructure)
        .ok_or_else(|| format!("Flow destructure {destructure:?} has no operation"))?;
    let crate::tir::TirData::Extra(range) = inst.data else {
        return Err("Flow destructure has malformed payload".into());
    };
    let words = flow.values.extra_words(range)?;
    let view = crate::tir::destructure_extra::try_decode(words)
        .ok_or_else(|| "Flow destructure has malformed payload".to_string())?;
    let rhs = ValueId::from_tir(view.rhs);
    let mut tokens = places.iter();
    for field in view.fields.iter().filter(|field| field.bind.is_some()) {
        let Some(place) = tokens.next() else {
            return Err("Flow destructure has too few owner tokens".into());
        };
        let (token_id, token) = token_inst(flow, *place)?;
        let crate::tir::TirData::FieldAccess {
            object,
            field_index,
        } = token.data
        else {
            return Err("Flow destructure owner token is not a field access".into());
        };
        if object != rhs || field_index != field.field_index {
            return Err("Flow destructure owner token has the wrong receiver or field".into());
        }
        if flow.place(*place).binding_id() != field.bind {
            return Err("Flow destructure owner token has the wrong binding".into());
        }
        if !pool.compatible(token.ty, field.ty) {
            return Err("Flow destructure owner token has an incompatible type".into());
        }
        require_projection(flow, pool, token_id, rhs, field_index)?;
    }
    if tokens.next().is_some() {
        return Err("Flow destructure has too many owner tokens".into());
    }
    Ok(())
}

fn require_owner_tokens(flow: &Flow, pool: &InternPool) -> Result<(), String> {
    for (owner, places) in flow.token_places_iter() {
        match flow.values.get(owner).map(|inst| inst.tag) {
            Some(crate::tir::TirTag::Match) => {
                require_match_tokens(flow, pool, owner, places)?;
            }
            Some(crate::tir::TirTag::Destructure) => {
                require_destructure_tokens(flow, pool, owner, places)?;
            }
            _ => return Err("Flow owner tokens have an invalid parent".into()),
        }
    }
    Ok(())
}

fn if_conditions(flow: &Flow, if_inst: ValueId) -> Result<Vec<ValueId>, String> {
    let range = operation_extra(flow, if_inst, crate::tir::TirTag::IfStmt)?;
    let words = flow.values.extra_words(range)?;
    let malformed = || format!("Flow IfStmt {if_inst:?} has a malformed payload");
    let count = |index| {
        words
            .get(index)
            .copied()
            .map(|count| count as usize)
            .ok_or_else(malformed)
    };
    let mut conditions = vec![flow.values.extra_value_at(range, 0).ok_or_else(malformed)?];
    let then_count = count(1)?;
    let mut pos = 2usize.checked_add(then_count).ok_or_else(malformed)?;
    let elif_count = count(pos)?;
    pos = pos.checked_add(1).ok_or_else(malformed)?;
    for _ in 0..elif_count {
        conditions.push(
            flow.values
                .extra_value_at(range, pos)
                .ok_or_else(malformed)?,
        );
        let body_count = count(pos + 1)?;
        pos = pos
            .checked_add(2)
            .and_then(|pos| pos.checked_add(body_count))
            .ok_or_else(malformed)?;
    }
    let else_marker = count(pos)?;
    if else_marker > 1 {
        return Err(malformed());
    }
    pos = pos.checked_add(1).ok_or_else(malformed)?;
    if else_marker == 1 {
        let else_count = count(pos)?;
        pos = pos
            .checked_add(1)
            .and_then(|pos| pos.checked_add(else_count))
            .ok_or_else(malformed)?;
    }
    if pos != words.len() {
        return Err(malformed());
    }
    Ok(conditions)
}

fn require_elif_conditions(flow: &Flow) -> Result<(), String> {
    for (&if_inst, arms) in &flow.branch_arms {
        let conditions = if_conditions(flow, if_inst)?;
        if conditions.len() != arms.elif_blocks.len() + 1 {
            return Err("Flow elif count does not match its IfStmt".into());
        }
        for (index, &block) in arms.elif_blocks.iter().enumerate() {
            let Terminator::Branch { cond, .. } = flow.term(block) else {
                return Err("Flow elif block does not end in a branch".into());
            };
            if *cond != conditions[index + 1] {
                return Err("Flow elif condition does not match its IfStmt".into());
            }
        }
    }
    Ok(())
}

fn operation_extra(
    flow: &Flow,
    value: ValueId,
    tag: crate::tir::TirTag,
) -> Result<crate::extra::ExtraRange, String> {
    let inst = flow
        .values
        .get(value)
        .ok_or_else(|| format!("Flow terminator operation {value:?} is missing"))?;
    if inst.tag != tag {
        return Err(format!(
            "Flow terminator operation {value:?} has the wrong instruction tag"
        ));
    }
    match inst.data {
        crate::tir::TirData::Extra(range) => Ok(range),
        _ => Err(format!(
            "Flow terminator operation {value:?} has no structural payload"
        )),
    }
}

fn require_terminator_consistency(flow: &Flow, block: BlockId) -> Result<(), String> {
    match *flow.term(block) {
        Terminator::Branch { cond, .. } => {
            if let Some(if_inst) = flow.branch_if(block) {
                let range = operation_extra(flow, if_inst, crate::tir::TirTag::IfStmt)?;
                if flow.values.extra_value_at(range, 0) != Some(cond) {
                    return Err("Flow terminator condition does not match its IfStmt".into());
                }
            }
        }
        Terminator::Switch {
            match_inst,
            scrutinee,
            arms,
            ..
        } => {
            let view = flow.values.try_match_view(match_inst)?;
            let arm_range = arms
                .try_as_range()
                .ok_or_else(|| "Flow switch arm range overflows".to_string())?;
            let arm_count = flow
                .extra
                .get(arm_range)
                .ok_or_else(|| "Flow switch arm range is out of bounds".to_string())?
                .len();
            if flow.term_payload(block) != Some(match_inst)
                || view.scrutinee != scrutinee
                || view.len() != arm_count
            {
                return Err(
                    "Flow terminator scrutinee or arm count does not match its Match".into(),
                );
            }
        }
        Terminator::WhileTest {
            loop_inst, cond, ..
        } => {
            let range = operation_extra(flow, loop_inst, crate::tir::TirTag::WhileLoop)?;
            if flow.values.extra_value_at(range, 0) != Some(cond) {
                return Err("Flow terminator condition does not match its WhileLoop".into());
            }
        }
        Terminator::ForTest {
            loop_inst,
            var,
            end,
            ..
        } => {
            let range = operation_extra(flow, loop_inst, crate::tir::TirTag::ForRange)?;
            let binding = flow.values.extra_binding_at(range, 0);
            let expected_place = binding.and_then(|id| flow.resolve(id));
            if expected_place != Some(var) || flow.values.extra_value_at(range, 2) != Some(end) {
                return Err("Flow terminator operands do not match their ForRange".into());
            }
        }
        Terminator::Return { value } => {
            let valid = flow.term_payload(block).is_some_and(|payload| {
                flow.values
                    .get(payload)
                    .is_some_and(|inst| {
                        inst.tag == crate::tir::TirTag::Return
                            && matches!(inst.data, crate::tir::TirData::UnOp(expected) if expected == value)
                    })
            });
            if !valid {
                return Err("Flow terminator value does not match its Return".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn require_use(
    flow: &Flow,
    value: ValueId,
    block: BlockId,
    position: u32,
    productions: &[Option<Production>],
    dominators: &Dominators,
) -> Result<(), String> {
    value_type(flow, value)?;
    if value.is_param() {
        return Ok(());
    }
    let production = productions
        .get(value.index())
        .and_then(|production| *production)
        .ok_or_else(|| {
            format!("Flow value {value:?} is unavailable at {block:?} step {position}")
        })?;
    if !dominators.contains(production.block, block)
        || (production.block == block && !production.at_entry && production.step >= position)
    {
        return Err(format!(
            "Flow value {value:?} is unavailable at {block:?} step {position}"
        ));
    }
    Ok(())
}

impl Flow {
    pub fn require_available(&self, pool: &InternPool) -> Result<(), String> {
        self.require_layout(pool)?;
        self.require_available_values(pool)
    }

    fn require_available_values(&self, pool: &InternPool) -> Result<(), String> {
        let stamp = self.representation_stamp();
        self.require_current_values_at(stamp)?;
        let check_write_types = self.source_execution_stamp != stamp;
        for (index, _) in self.values.instructions.iter().enumerate().skip(1) {
            let value = ValueId::from_tir(TirRef::from_raw(index as u32));
            self.values.require_shape(value)?;
            if check_write_types {
                require_write_types(self, pool, value)?;
            }
            require_aggregate_types(self, pool, value)?;
            require_value_binding(self, value)?;
            require_slice_types(self, pool, value)?;
            require_unary_types(self, pool, value)?;
            require_binary_types(self, pool, value)?;
        }
        let graph = graph(self)?;
        for (index, _) in self.blocks.iter().enumerate() {
            let block = BlockId(index as u32);
            if self.successors(block) != graph.successors[index]
                || self.predecessors(block) != graph.predecessors[index]
            {
                return Err(format!("Flow block {block:?} has stale edge metadata"));
            }
            steps_for(self, block)?;
            require_terminator_consistency(self, block)?;
        }
        require_elif_conditions(self)?;
        let dominators = dominators(&graph, self.entry)?;
        require_short_circuit_conditions(self, &dominators.reachable)?;
        let productions = productions(self, &dominators)?;
        self.validate_call_mutations(pool)?;

        for (index, reachable) in dominators.reachable.iter().enumerate() {
            if !reachable {
                continue;
            }
            let block = BlockId(index as u32);
            let steps = steps_for(self, block)?;
            for (position, step) in steps.iter().enumerate() {
                let value = step.inst;
                if productions
                    .get(value.index())
                    .and_then(|production| *production)
                    .is_some_and(|production| production.at_entry && production.block == block)
                {
                    continue;
                }
                let required_write = self.operation_write(value)?;
                if step.facts.write != required_write {
                    return Err(format!(
                        "Flow step {value:?} write facts do not match its operation"
                    ));
                }
                let view_valid = match (step.facts.view, self.operation_view_base(value)) {
                    (None, None) => true,
                    (Some(place), Some((expected_base, expected_ty))) => {
                        matches!(
                            self.places.get(place.0 as usize),
                            Some(super::Place::View { producer, base, ty })
                                if *producer == value && *base == expected_base && *ty == expected_ty
                        )
                    }
                    _ => false,
                };
                if !view_valid {
                    return Err(format!(
                        "Flow step {value:?} view facts do not match its operation"
                    ));
                }
                let required_read = self.operation_read_place(value);
                if step.facts.read != required_read {
                    return Err(format!(
                        "Flow step {value:?} read facts do not match its operation: recorded {:?}, expected {required_read:?}, operation {:?}",
                        step.facts.read,
                        self.values.inst(value)
                    ));
                }
                if let crate::tir::TirData::FieldAccess {
                    object,
                    field_index,
                } = self.values.inst(value).data
                {
                    require_projection(self, pool, value, object, field_index)?;
                }
                self.values.walk_operands(value, &mut |operand| {
                    require_use(
                        self,
                        operand,
                        block,
                        position as u32,
                        &productions,
                        &dominators,
                    )
                })?;
            }
            let position = steps.len() as u32;
            match self.term(block) {
                Terminator::Branch { cond, .. } | Terminator::WhileTest { cond, .. } => {
                    require_use(self, *cond, block, position, &productions, &dominators)?;
                }
                Terminator::Switch { scrutinee, .. } => {
                    require_use(self, *scrutinee, block, position, &productions, &dominators)?;
                }
                Terminator::ForTest { end, .. } => {
                    require_use(self, *end, block, position, &productions, &dominators)?;
                    let end_ty = value_type(self, *end)?;
                    if end_ty != pool.int() && !pool.is_error(end_ty) {
                        return Err(format!("Flow range end has type {end_ty:?}, expected int"));
                    }
                }
                Terminator::For { loop_inst, .. } => {
                    let range = operation_extra(self, *loop_inst, crate::tir::TirTag::ForRange)?;
                    let start = self
                        .values
                        .extra_value_at(range, 1)
                        .ok_or_else(|| format!("Flow range {loop_inst:?} has no start operand"))?;
                    require_use(self, start, block, position, &productions, &dominators)?;
                    let start_ty = value_type(self, start)?;
                    if start_ty != pool.int() && !pool.is_error(start_ty) {
                        return Err(format!(
                            "Flow range start has type {start_ty:?}, expected int"
                        ));
                    }
                }
                Terminator::Call { call, .. } => {
                    self.values.walk_operands(*call, &mut |operand| {
                        require_use(self, operand, block, position, &productions, &dominators)
                    })?;
                }
                Terminator::Return { value } => {
                    require_use(self, *value, block, position, &productions, &dominators)?;
                }
                Terminator::Goto { .. }
                | Terminator::While { .. }
                | Terminator::Backedge { .. }
                | Terminator::Break { .. }
                | Terminator::Continue { .. }
                | Terminator::ReturnVoid
                | Terminator::Unreachable => {}
            }
        }

        for join in &self.joins {
            let target_index = join.target.0 as usize;
            if target_index >= self.blocks.len() || !dominators.reachable[target_index] {
                continue;
            }
            let result_ty = value_type(self, join.result)?;
            let args = arguments(self, join)?;
            let mut expected: Vec<BlockId> = graph.predecessors[target_index]
                .iter()
                .copied()
                .filter(|pred| dominators.reachable[pred.0 as usize])
                .collect();
            expected.sort_unstable();
            let mut actual = Vec::with_capacity(args.len());
            let mut seen = HashSet::new();
            for arg in args {
                if !seen.insert(arg.source) {
                    return Err(format!(
                        "Flow join argument source {:?} is duplicated",
                        arg.source
                    ));
                }
                actual.push(arg.source);
                let source_index = arg.source.0 as usize;
                if source_index >= self.blocks.len() || !dominators.reachable[source_index] {
                    return Err(format!(
                        "Flow join argument source {:?} is unreachable",
                        arg.source
                    ));
                }
                let source = arg.source;
                let position = steps_for(self, source)?.len() as u32;
                require_use(self, arg.value, source, position, &productions, &dominators)?;
                let arg_ty = value_type(self, arg.value)?;
                if !pool.compatible(result_ty, arg_ty) {
                    return Err(format!(
                        "Flow join argument type {arg_ty:?} does not match result type {result_ty:?}"
                    ));
                }
            }
            actual.sort_unstable();
            if actual != expected {
                return Err(format!(
                    "Flow join argument sources do not match incoming edges at {:?}",
                    join.target
                ));
            }
        }
        require_owner_tokens(self, pool)?;
        Ok(())
    }
}
