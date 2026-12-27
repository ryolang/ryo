use std::collections::HashMap;

use super::availability::refresh_graph;
use super::{BlockId, BranchArms, Flow, Terminator, ValueId};
use crate::tir::TirData;

/// An unverified Flow version. Publication consumes the builder only after
/// availability and join verification succeed.
pub struct FlowTransform {
    flow: Flow,
    error: Option<String>,
    graph_dirty: bool,
}

impl Flow {
    pub fn transform(&self) -> FlowTransform {
        FlowTransform {
            flow: self.clone(),
            error: None,
            graph_dirty: false,
        }
    }
}

impl FlowTransform {
    fn fail(&mut self, error: String) {
        if self.error.is_none() {
            self.error = Some(error);
        }
    }

    pub fn replace_value(mut self, value: ValueId, data: TirData<ValueId>) -> Self {
        let Some(inst) = self.flow.values.instructions.get_mut(value.index()) else {
            self.fail(format!("Flow value {value:?} has no operation"));
            return self;
        };
        if match (inst.data, data) {
            (TirData::Var(previous), TirData::Var(next)) => previous != next,
            (TirData::Var(_), _) => true,
            _ => false,
        } {
            self.fail(
                "Flow variable binding identity or type changes require rebuilt binding availability, read facts, and mutation facts"
                    .into(),
            );
            return self;
        }
        inst.data = data;
        self
    }

    pub fn replace_join_argument(mut self, index: usize, value: ValueId) -> Self {
        let Some(arg) = self.flow.join_args.get_mut(index) else {
            self.fail(format!("Flow join argument {index} is out of bounds"));
            return self;
        };
        arg.value = value;
        self
    }

    pub fn remove_join_argument(mut self, index: usize) -> Self {
        if index >= self.flow.join_args.len() {
            self.fail(format!("Flow join argument {index} is out of bounds"));
            return self;
        }
        self.flow.join_args.remove(index);
        for join in &mut self.flow.joins {
            if (index as u32) < join.args.start {
                join.args.start -= 1;
            }
            if (index as u32) < join.args.end {
                join.args.end -= 1;
            }
        }
        self
    }

    pub fn renumber_blocks(mut self, order: &[u32]) -> Self {
        let count = self.flow.blocks.len();
        if order.len() != count {
            self.fail(format!(
                "Flow block permutation has {} entries, expected {count}",
                order.len()
            ));
            return self;
        }
        let mut old_to_new = vec![BlockId::NONE; count];
        for (new, &old) in order.iter().enumerate() {
            let Some(slot) = old_to_new.get_mut(old as usize) else {
                self.fail(format!("Flow block {old} is out of bounds"));
                return self;
            };
            if *slot != BlockId::NONE {
                self.fail(format!("Flow block {old} occurs more than once"));
                return self;
            }
            *slot = BlockId(new as u32);
        }

        let previous = self.flow.clone();
        let mut blocks = Vec::with_capacity(count);
        let mut terms = Vec::with_capacity(count);
        let mut steps = Vec::new();
        let mut term_payload = Vec::with_capacity(count);
        for &old in order {
            let id = BlockId(old);
            let mut header = previous.blocks[old as usize];
            let block_steps = previous.block_steps(id);
            header.steps_start = if block_steps.is_empty() {
                u32::MAX
            } else {
                steps.len() as u32
            };
            steps.extend(block_steps);
            blocks.push(header);
            terms.push(map_terminator(previous.terms[old as usize], &old_to_new));
            term_payload.push(previous.term_payload[old as usize]);
        }

        self.flow.entry = old_to_new[previous.entry.0 as usize];
        self.flow.forward_order = previous
            .forward_order()
            .map(|block| old_to_new[block.0 as usize])
            .collect();
        self.flow.implicit_fallthrough = previous
            .implicit_fallthrough
            .map(|block| old_to_new[block.0 as usize]);
        self.flow.blocks = blocks;
        self.flow.terms = terms;
        self.flow.steps = steps;
        self.flow.term_payload = term_payload;
        for term in &self.flow.terms {
            if let Terminator::Switch { arms, .. } = *term {
                for index in arms.as_range() {
                    self.flow.extra[index] = old_to_new[self.flow.extra[index] as usize].0;
                }
            }
        }
        for join in &mut self.flow.joins {
            join.target = old_to_new[join.target.0 as usize];
        }
        for arg in &mut self.flow.join_args {
            arg.source = old_to_new[arg.source.0 as usize];
        }

        self.flow.inst_meta = previous.inst_meta.clone();
        for meta in &mut self.flow.inst_meta {
            meta.step = None;
            meta.block = None;
            meta.term_block = meta.term_block.map(|block| old_to_new[block as usize].0);
        }
        for (index, step) in self.flow.steps.iter().enumerate() {
            self.flow.inst_meta[step.inst.index()].step = Some(index as u32);
        }
        for (index, header) in self.flow.blocks.iter().enumerate() {
            if header.steps_len == 0 {
                continue;
            }
            for step in header.steps_start..header.steps_start + header.steps_len {
                self.flow.inst_meta[self.flow.steps[step as usize].inst.index()].block =
                    Some(index as u32);
            }
        }
        self.flow.branch_if = previous
            .branch_if
            .iter()
            .map(|(block, inst)| (old_to_new[block.0 as usize], *inst))
            .collect();
        self.flow.branch_arms = previous
            .branch_arms
            .iter()
            .map(|(inst, arms)| {
                (
                    *inst,
                    BranchArms {
                        then_block: old_to_new[arms.then_block.0 as usize],
                        elif_blocks: arms
                            .elif_blocks
                            .iter()
                            .map(|block| old_to_new[block.0 as usize])
                            .collect(),
                        else_block: old_to_new[arms.else_block.0 as usize],
                        join: old_to_new[arms.join.0 as usize],
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        self.graph_dirty = true;
        self
    }

    pub fn finish(mut self, pool: &crate::types::InternPool) -> Result<Flow, String> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.graph_dirty {
            refresh_graph(&mut self.flow)?;
        }
        self.flow.identity = crate::artifact::ArtifactId::fresh();
        self.flow.content_stamp = self.flow.representation_stamp();
        self.flow.require_available(pool)?;
        Ok(self.flow)
    }
}

fn map_terminator(term: Terminator, old_to_new: &[BlockId]) -> Terminator {
    let map = |block: BlockId| old_to_new[block.0 as usize];
    match term {
        Terminator::Goto { target } => Terminator::Goto {
            target: map(target),
        },
        Terminator::Branch { cond, then_, else_ } => Terminator::Branch {
            cond,
            then_: map(then_),
            else_: map(else_),
        },
        Terminator::Switch {
            match_inst,
            scrutinee,
            arms,
            join,
        } => Terminator::Switch {
            match_inst,
            scrutinee,
            arms,
            join: join.map(map),
        },
        Terminator::While { loop_inst, header } => Terminator::While {
            loop_inst,
            header: map(header),
        },
        Terminator::For { loop_inst, header } => Terminator::For {
            loop_inst,
            header: map(header),
        },
        Terminator::WhileTest {
            loop_inst,
            cond,
            body,
            exit,
        } => Terminator::WhileTest {
            loop_inst,
            cond,
            body: map(body),
            exit: map(exit),
        },
        Terminator::ForTest {
            loop_inst,
            var,
            end,
            body,
            exit,
        } => Terminator::ForTest {
            loop_inst,
            var,
            end,
            body: map(body),
            exit: map(exit),
        },
        Terminator::Backedge { to, inc } => Terminator::Backedge { to: map(to), inc },
        Terminator::Break { target } => Terminator::Break {
            target: map(target),
        },
        Terminator::Continue { target } => Terminator::Continue {
            target: map(target),
        },
        Terminator::Call { call, next } => Terminator::Call {
            call,
            next: map(next),
        },
        Terminator::Return { value } => Terminator::Return { value },
        Terminator::ReturnVoid => Terminator::ReturnVoid,
        Terminator::Unreachable => Terminator::Unreachable,
    }
}
