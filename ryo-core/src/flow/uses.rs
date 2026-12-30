use super::{BlockId, Flow, ValueId};
use crate::tir::TirTag;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UseKind {
    Operand { index: u32 },
    Terminator,
    JoinArgument { source: BlockId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UseSite {
    pub user: ValueId,
    pub kind: UseKind,
}

#[derive(Clone, Debug, Default)]
pub struct UseTable {
    by_value: Vec<Range<usize>>,
    by_param: Vec<Range<usize>>,
    sites: Vec<UseSite>,
}

impl UseTable {
    pub fn get(&self, value: ValueId) -> &[UseSite] {
        let range = if let Some(index) = value.as_param_index() {
            self.by_param.get(index as usize)
        } else {
            self.by_value.get(value.index())
        };
        range.map_or(&[], |range| self.sites.get(range.clone()).unwrap_or(&[]))
    }
}

struct UseTableBuilder {
    by_value: Vec<usize>,
    by_param: Vec<usize>,
    indexed: Vec<(ValueId, UseSite)>,
}

impl UseTableBuilder {
    fn new(values: usize, params: usize) -> Self {
        Self {
            by_value: vec![0; values],
            by_param: vec![0; params],
            indexed: Vec::new(),
        }
    }

    fn push(&mut self, value: ValueId, site: UseSite) -> Result<(), String> {
        let count = if let Some(index) = value.as_param_index() {
            self.by_param
                .get_mut(index as usize)
                .ok_or_else(|| format!("Flow parameter index {index} is out of bounds"))?
        } else {
            self.by_value
                .get_mut(value.index())
                .ok_or_else(|| format!("Flow value {value:?} has no operation"))?
        };
        *count = count
            .checked_add(1)
            .ok_or_else(|| format!("Flow value {value:?} has too many uses"))?;
        self.indexed.push((value, site));
        Ok(())
    }

    fn finish(self) -> UseTable {
        let mut total = 0;
        let by_value = use_ranges(&self.by_value, &mut total);
        let by_param = use_ranges(&self.by_param, &mut total);
        debug_assert_eq!(total, self.indexed.len());
        let mut value_cursors = self.by_value;
        let mut param_cursors = self.by_param;
        for (index, cursor) in value_cursors.iter_mut().enumerate() {
            *cursor = by_value[index].start;
        }
        for (index, cursor) in param_cursors.iter_mut().enumerate() {
            *cursor = by_param[index].start;
        }

        let mut slots = vec![None; self.indexed.len()];
        for (value, site) in self.indexed {
            let cursor = if let Some(index) = value.as_param_index() {
                &mut param_cursors[index as usize]
            } else {
                &mut value_cursors[value.index()]
            };
            slots[*cursor] = Some(site);
            *cursor += 1;
        }
        let sites = slots
            .into_iter()
            .map(|site| site.expect("every Flow use-site slot is initialized"))
            .collect();
        UseTable {
            by_value,
            by_param,
            sites,
        }
    }
}

fn use_ranges(counts: &[usize], total: &mut usize) -> Vec<Range<usize>> {
    counts
        .iter()
        .map(|&count| {
            let start = *total;
            *total += count;
            start..*total
        })
        .collect()
}

impl Flow {
    pub fn uses_of(&self, value: ValueId) -> &[UseSite] {
        self.uses.get(value)
    }

    pub fn statement_root(&self, value: ValueId) -> Option<ValueId> {
        self.inst_meta
            .get(value.index())?
            .statement
            .map(ValueId::from_raw)
    }

    pub fn is_statement_root(&self, value: ValueId) -> bool {
        self.statement_root(value) == Some(value)
    }

    pub fn statement_parent(&self, value: ValueId) -> Option<ValueId> {
        self.inst_meta
            .get(value.index())?
            .statement_parent
            .map(ValueId::from_raw)
    }

    pub(super) fn build_use_table(&self) -> Result<UseTable, String> {
        let mut uses =
            UseTableBuilder::new(self.values.instructions.len(), self.values.params().len());
        for step in &self.steps {
            self.record_operation_uses(&mut uses, step.inst)?;
        }
        let branch_users = self.branch_users()?;
        for (index, term) in self.terms.iter().enumerate() {
            let block = BlockId(index as u32);
            match *term {
                super::Terminator::Branch { cond, .. } => {
                    if branch_users[index].is_empty() {
                        return Err(format!(
                            "Flow branch terminator at {block:?} has no consuming operation"
                        ));
                    }
                    for user in &branch_users[index] {
                        uses.push(
                            cond,
                            UseSite {
                                user: *user,
                                kind: UseKind::Terminator,
                            },
                        )?;
                    }
                }
                super::Terminator::Switch {
                    match_inst,
                    scrutinee,
                    ..
                } => {
                    uses.push(
                        scrutinee,
                        UseSite {
                            user: match_inst,
                            kind: UseKind::Terminator,
                        },
                    )?;
                    if self.match_result(match_inst).is_none() {
                        let view = self.values.try_match_view(match_inst)?;
                        for arm in view.arms() {
                            if let crate::tir::MatchBodyView::Expr(body) = arm.body {
                                uses.push(
                                    body,
                                    UseSite {
                                        user: match_inst,
                                        kind: UseKind::Terminator,
                                    },
                                )?;
                            }
                        }
                    }
                }
                super::Terminator::For { loop_inst, .. } => {
                    let start = self.for_range_start(loop_inst)?;
                    uses.push(
                        start,
                        UseSite {
                            user: loop_inst,
                            kind: UseKind::Terminator,
                        },
                    )?;
                }
                super::Terminator::WhileTest {
                    loop_inst, cond, ..
                } => uses.push(
                    cond,
                    UseSite {
                        user: loop_inst,
                        kind: UseKind::Terminator,
                    },
                )?,
                super::Terminator::ForTest { loop_inst, end, .. } => uses.push(
                    end,
                    UseSite {
                        user: loop_inst,
                        kind: UseKind::Terminator,
                    },
                )?,
                super::Terminator::Call { call, .. } => {
                    self.record_operation_uses(&mut uses, call)?;
                }
                super::Terminator::Return { value } => {
                    let user = self.term_payload(block).ok_or_else(|| {
                        format!("Flow return terminator at {block:?} has no payload operation")
                    })?;
                    uses.push(
                        value,
                        UseSite {
                            user,
                            kind: UseKind::Terminator,
                        },
                    )?;
                }
                super::Terminator::Goto { .. }
                | super::Terminator::While { .. }
                | super::Terminator::Backedge { .. }
                | super::Terminator::Break { .. }
                | super::Terminator::Continue { .. }
                | super::Terminator::ReturnVoid
                | super::Terminator::Unreachable => {}
            }
        }
        for join in &self.joins {
            let range = join.args.start as usize..join.args.end as usize;
            let args = self
                .join_args
                .get(range)
                .ok_or_else(|| "Flow join argument range is out of bounds".to_string())?;
            for arg in args {
                uses.push(
                    arg.value,
                    UseSite {
                        user: join.result,
                        kind: UseKind::JoinArgument { source: arg.source },
                    },
                )?;
            }
        }
        Ok(uses.finish())
    }

    fn record_operation_uses(
        &self,
        uses: &mut UseTableBuilder,
        user: ValueId,
    ) -> Result<(), String> {
        let mut index = 0u32;
        self.values.walk_operands(user, &mut |value| {
            uses.push(
                value,
                UseSite {
                    user,
                    kind: UseKind::Operand { index },
                },
            )?;
            index += 1;
            Ok(())
        })
    }

    fn for_range_start(&self, loop_inst: ValueId) -> Result<ValueId, String> {
        let inst = self
            .values
            .get(loop_inst)
            .ok_or_else(|| format!("Flow range {loop_inst:?} has no operation"))?;
        let crate::tir::TirData::Extra(range) = inst.data else {
            return Err(format!(
                "Flow range {loop_inst:?} has no structural payload"
            ));
        };
        self.values
            .extra_value_at(range, 1)
            .ok_or_else(|| format!("Flow range {loop_inst:?} has no start operand"))
    }

    fn branch_users(&self) -> Result<Vec<Vec<ValueId>>, String> {
        let mut elif_users = vec![None; self.blocks.len()];
        for (user, arms) in &self.branch_arms {
            for block in &arms.elif_blocks {
                let slot = elif_users
                    .get_mut(block.0 as usize)
                    .ok_or_else(|| format!("Flow elif block {block:?} is out of bounds"))?;
                if slot.replace(*user).is_some() {
                    return Err(format!("Flow elif block {block:?} has multiple owners"));
                }
            }
        }

        let mut source_users = vec![Vec::new(); self.blocks.len()];
        let mut target_users = vec![Vec::new(); self.blocks.len()];
        for join in &self.joins {
            if !self
                .values
                .get(join.result)
                .is_some_and(|inst| matches!(inst.tag, TirTag::BoolAnd | TirTag::BoolOr))
            {
                continue;
            }
            if let Some(users) = target_users.get_mut(join.target.0 as usize) {
                users.push(join.result);
            }
            let range = join.args.start as usize..join.args.end as usize;
            let args = self
                .join_args
                .get(range)
                .ok_or_else(|| "Flow join argument range is out of bounds".to_string())?;
            for arg in args {
                if let Some(users) = source_users.get_mut(arg.source.0 as usize) {
                    users.push(join.result);
                }
            }
        }

        let mut users = vec![Vec::new(); self.blocks.len()];
        for (index, term) in self.terms.iter().enumerate() {
            let super::Terminator::Branch { then_, else_, .. } = *term else {
                continue;
            };
            let block = BlockId(index as u32);
            if let Some(user) = self.term_payload(block).or(elif_users[index]) {
                users[index].push(user);
                continue;
            }
            for user in source_users[index]
                .iter()
                .chain(target_users.get(then_.0 as usize).into_iter().flatten())
                .chain(target_users.get(else_.0 as usize).into_iter().flatten())
            {
                if !users[index].contains(user) {
                    users[index].push(*user);
                }
            }
        }
        Ok(users)
    }
}
