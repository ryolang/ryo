use super::{BlockId, Flow, ValueId};
use crate::tir::TirTag;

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
    by_value: Vec<Vec<UseSite>>,
}

impl UseTable {
    pub fn get(&self, value: ValueId) -> &[UseSite] {
        self.by_value.get(value.index()).map_or(&[], Vec::as_slice)
    }

    fn push(&mut self, value: ValueId, site: UseSite) -> Result<(), String> {
        if value.is_param() {
            return Ok(());
        }
        let uses = self
            .by_value
            .get_mut(value.index())
            .ok_or_else(|| format!("Flow value {value:?} has no operation"))?;
        uses.push(site);
        Ok(())
    }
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

    pub(super) fn build_use_table(&self) -> Result<UseTable, String> {
        let mut uses = UseTable {
            by_value: vec![Vec::new(); self.values.instructions.len()],
        };
        for step in &self.steps {
            self.record_operation_uses(&mut uses, step.inst)?;
        }
        let branch_users = self.branch_users()?;
        for (index, term) in self.terms.iter().enumerate() {
            let block = BlockId(index as u32);
            match *term {
                super::Terminator::Branch { cond, .. } => {
                    let user = branch_users[index].ok_or_else(|| {
                        format!("Flow branch terminator at {block:?} has no consuming operation")
                    })?;
                    uses.push(
                        cond,
                        UseSite {
                            user,
                            kind: UseKind::Terminator,
                        },
                    )?;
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
        Ok(uses)
    }

    fn record_operation_uses(&self, uses: &mut UseTable, user: ValueId) -> Result<(), String> {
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

    fn branch_users(&self) -> Result<Vec<Option<ValueId>>, String> {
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

        let mut source_users = vec![None; self.blocks.len()];
        let mut target_users = vec![None; self.blocks.len()];
        for join in &self.joins {
            if !self
                .values
                .get(join.result)
                .is_some_and(|inst| matches!(inst.tag, TirTag::BoolAnd | TirTag::BoolOr))
            {
                continue;
            }
            if let Some(slot) = target_users.get_mut(join.target.0 as usize)
                && slot
                    .replace(join.result)
                    .is_some_and(|previous| previous != join.result)
            {
                return Err(format!(
                    "Flow logical join target {:?} has multiple consumers",
                    join.target
                ));
            }
            let range = join.args.start as usize..join.args.end as usize;
            let args = self
                .join_args
                .get(range)
                .ok_or_else(|| "Flow join argument range is out of bounds".to_string())?;
            for arg in args {
                if let Some(slot) = source_users.get_mut(arg.source.0 as usize)
                    && slot
                        .replace(join.result)
                        .is_some_and(|previous| previous != join.result)
                {
                    return Err(format!(
                        "Flow logical join source {:?} has multiple consumers",
                        arg.source
                    ));
                }
            }
        }

        let mut users = vec![None; self.blocks.len()];
        for (index, term) in self.terms.iter().enumerate() {
            let super::Terminator::Branch { then_, else_, .. } = *term else {
                continue;
            };
            let block = BlockId(index as u32);
            if let Some(user) = self.term_payload(block).or(elif_users[index]) {
                users[index] = Some(user);
                continue;
            }
            if let Some(user) = source_users[index] {
                users[index] = Some(user);
                continue;
            }
            let then_user = target_users.get(then_.0 as usize).copied().flatten();
            let else_user = target_users.get(else_.0 as usize).copied().flatten();
            users[index] = match (then_user, else_user) {
                (Some(first), Some(second)) if first != second => {
                    return Err(format!(
                        "Flow branch terminator at {block:?} has multiple consuming operations"
                    ));
                }
                (Some(user), _) | (_, Some(user)) => Some(user),
                (None, None) => None,
            };
        }
        Ok(users)
    }
}
