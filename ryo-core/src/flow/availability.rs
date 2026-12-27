use std::collections::HashSet;

use super::{BlockId, Flow, Join, Step, Terminator, ValueId};
use crate::types::{InternPool, TypeId};

pub(super) struct Graph {
    pub successors: Vec<Vec<BlockId>>,
    pub predecessors: Vec<Vec<BlockId>>,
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
            Terminator::Switch { arms, .. } => {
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

fn reverse_postorder(graph: &Graph, entry: BlockId) -> Vec<BlockId> {
    let mut seen = vec![false; graph.successors.len()];
    let mut postorder = Vec::new();
    let mut stack = vec![(entry, 0usize)];
    seen[entry.0 as usize] = true;
    while let Some((block, next)) = stack.last_mut() {
        let index = block.0 as usize;
        if *next < graph.successors[index].len() {
            let successor = graph.successors[index][*next];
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

fn dominators(graph: &Graph, entry: BlockId) -> Result<Dominators, String> {
    let count = graph.successors.len();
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
            for &pred in &graph.predecessors[index] {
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
        complete_at(
            &mut productions,
            dominators,
            ValueId::from_tir(*if_inst),
            arms.join,
        )?;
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

fn value_type(flow: &Flow, value: ValueId) -> Result<TypeId, String> {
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
        self.require_current_values()?;
        let graph = graph(self)?;
        for (index, _) in self.blocks.iter().enumerate() {
            let block = BlockId(index as u32);
            if self.successors(block) != graph.successors[index]
                || self.predecessors(block) != graph.predecessors[index]
            {
                return Err(format!("Flow block {block:?} has stale edge metadata"));
            }
            steps_for(self, block)?;
        }
        let dominators = dominators(&graph, self.entry)?;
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
                let required_read = self.operation_read_place(value);
                if step.facts.read != required_read {
                    return Err(format!(
                        "Flow step {value:?} read facts do not match its operation: recorded {:?}, expected {required_read:?}, operation {:?}",
                        step.facts.read,
                        self.values.inst(value)
                    ));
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
                | Terminator::For { .. }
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
        Ok(())
    }
}
