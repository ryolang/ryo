//! CFG-derived operation regions and execution paths for ownership cleanup.
//!
//! Construct membership comes from Flow terminators and block boundaries,
//! with jump edges closing regions. Backward execution paths exclude backedge
//! and jump predecessors, keeping cleanup evidence on the same execution path.

use ryo_core::flow::{BlockId, Flow, Place, Terminator, ValueId, ValueTable};
use ryo_core::tir::{BindingId, Span, TirTag};
use ryo_core::types::TypeId;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

pub(crate) struct FlowRegions<'a> {
    flow: &'a Flow,
    constructs: HashMap<ValueId, OnceCell<HashSet<ValueId>>>,
    nested: OnceCell<HashSet<ValueId>>,
    match_nested: OnceCell<HashSet<ValueId>>,
}

impl std::ops::Deref for FlowRegions<'_> {
    type Target = ValueTable;

    fn deref(&self) -> &Self::Target {
        self.flow.values()
    }
}

impl<'a> FlowRegions<'a> {
    fn region_successors(&self, block: BlockId) -> &[BlockId] {
        match self.flow.term(block) {
            Terminator::Backedge { .. }
            | Terminator::Break { .. }
            | Terminator::Continue { .. } => &[],
            _ => self.flow.successors(block),
        }
    }

    pub(crate) fn flow(&self) -> &'a Flow {
        self.flow
    }

    pub(crate) fn new(flow: &'a Flow) -> Self {
        let constructs = (1..flow.values().len() as u32)
            .map(ValueId::from_raw)
            .filter(|&value| {
                matches!(
                    flow.values().inst(value).tag,
                    TirTag::IfStmt | TirTag::WhileLoop | TirTag::ForRange | TirTag::Match
                )
            })
            .map(|value| (value, OnceCell::new()))
            .collect();
        Self {
            flow,
            constructs,
            nested: OnceCell::new(),
            match_nested: OnceCell::new(),
        }
    }

    fn match_nested_values(&self) -> &HashSet<ValueId> {
        self.match_nested.get_or_init(|| {
            let mut nested = HashSet::new();
            for value in (1..self.flow.values().len() as u32).map(ValueId::from_raw) {
                if self.tag(value) == TirTag::Match {
                    nested.extend(
                        self.construct_values(value)
                            .into_iter()
                            .filter(|nested| *nested != value),
                    );
                }
            }
            nested
        })
    }

    fn nested_values(&self) -> &HashSet<ValueId> {
        self.nested.get_or_init(|| {
            let mut nested = HashSet::new();
            for value in (1..self.flow.values().len() as u32).map(ValueId::from_raw) {
                if self.is_construct(value) {
                    nested.extend(
                        self.construct_values(value)
                            .into_iter()
                            .filter(|nested| *nested != value),
                    );
                }
            }
            nested
        })
    }

    fn tag(&self, value: ValueId) -> TirTag {
        self.flow.values().inst(value).tag
    }

    pub(crate) fn ty(&self, value: ValueId) -> TypeId {
        if let Some(index) = value.as_param_index() {
            return self.params()[index as usize].ty;
        }
        self.inst(value).ty
    }

    pub(crate) fn span(&self, value: ValueId) -> Span {
        if let Some(index) = value.as_param_index() {
            return self.params()[index as usize].span;
        }
        self.flow.values().span(value)
    }

    fn is_construct(&self, value: ValueId) -> bool {
        if value.is_param() {
            return false;
        }
        matches!(
            self.tag(value),
            TirTag::IfStmt | TirTag::WhileLoop | TirTag::ForRange | TirTag::Match
        )
    }

    fn boundary(&self, value: ValueId) -> Option<BlockId> {
        let block = self.flow.term_block_of(value)?;
        match (self.tag(value), self.flow.term(block)) {
            (TirTag::IfStmt, _) => Some(self.flow.branch_arm_blocks(value).join),
            (TirTag::Match, Terminator::Switch { join, .. }) => *join,
            (
                TirTag::WhileLoop | TirTag::ForRange,
                Terminator::While { header, .. } | Terminator::For { header, .. },
            ) => {
                let mut stack = vec![*header];
                let mut seen = HashSet::new();
                while let Some(candidate) = stack.pop() {
                    if !seen.insert(candidate) {
                        continue;
                    }
                    match self.flow.term(candidate) {
                        Terminator::WhileTest {
                            loop_inst, exit, ..
                        }
                        | Terminator::ForTest {
                            loop_inst, exit, ..
                        } if *loop_inst == value => {
                            return Some(*exit);
                        }
                        _ => stack.extend_from_slice(self.flow.successors(candidate)),
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn construct_values(&self, root: ValueId) -> HashSet<ValueId> {
        self.constructs[&root]
            .get_or_init(|| self.compute_construct_values(root))
            .clone()
    }

    fn compute_construct_values(&self, root: ValueId) -> HashSet<ValueId> {
        let Some(start) = self.flow.term_block_of(root) else {
            return HashSet::from([root]);
        };
        let boundary = self.boundary(root);
        let mut blocks = HashSet::new();
        let mut stack = vec![start];
        while let Some(block) = stack.pop() {
            if Some(block) == boundary || !blocks.insert(block) {
                continue;
            }
            stack.extend_from_slice(self.region_successors(block));
        }
        let mut values = HashSet::from([root]);
        let inputs: Vec<ValueId> = match self.tag(root) {
            TirTag::IfStmt => vec![self.flow.values().if_stmt_view(root).cond],
            TirTag::Match => vec![self.flow.values().match_view(root).scrutinee],
            TirTag::WhileLoop => vec![self.flow.values().while_loop_view(root).cond],
            TirTag::ForRange => {
                let view = self.flow.values().for_range_view(root);
                vec![view.start, view.end]
            }
            _ => Vec::new(),
        };
        for input in inputs {
            self.collect(input, &mut values);
        }
        for block in blocks {
            if block != start {
                values.extend(self.flow.block_steps(block).iter().map(|step| step.inst));
            }
            values.extend(self.flow.term_payload(block));
        }
        self.extend_nested_token_values(&mut values);
        values
    }

    pub(crate) fn contains(&self, root: ValueId, target: ValueId) -> bool {
        if root == target {
            return true;
        }
        if self.is_construct(root) {
            return self.construct_values(root).contains(&target);
        }
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(current) = stack.pop() {
            if current == target {
                return true;
            }
            if current.is_param() {
                continue;
            }
            if !seen.insert(current) {
                continue;
            }
            if self.is_construct(current) {
                if self.construct_values(current).contains(&target) {
                    return true;
                }
                continue;
            }
            self.flow
                .values()
                .walk_child_operands(current, &mut |child| {
                    stack.push(child);
                    Ok(())
                })
                .expect("verified Flow operands");
        }
        false
    }

    pub(crate) fn collect(&self, root: ValueId, out: &mut HashSet<ValueId>) {
        if self.is_construct(root) {
            out.extend(self.construct_values(root));
            return;
        }
        let mut stack = vec![root];
        while let Some(current) = stack.pop() {
            if current.is_param() {
                out.insert(current);
                continue;
            }
            if !out.insert(current) {
                continue;
            }
            if self.is_construct(current) {
                out.extend(self.construct_values(current));
                continue;
            }
            self.flow
                .values()
                .walk_child_operands(current, &mut |child| {
                    stack.push(child);
                    Ok(())
                })
                .expect("verified Flow operands");
        }
    }

    // Owner-token instructions have no Flow step; attach them to their match arm.
    fn extend_token_values(
        &self,
        match_inst: ValueId,
        arm_index: Option<usize>,
        values: &mut HashSet<ValueId>,
    ) {
        let view = self.flow.values().match_view(match_inst);
        for &place in self.flow.token_places(match_inst) {
            let Place::Token { inst, binding, .. } = self.flow.place(place) else {
                continue;
            };
            let in_arm = arm_index.is_none_or(|index| {
                view.arm(index)
                    .bindings()
                    .any(|candidate| candidate.id == *binding)
            });
            if in_arm {
                values.insert(*inst);
            }
        }
    }

    fn extend_nested_token_values(&self, values: &mut HashSet<ValueId>) {
        let matches: Vec<_> = values
            .iter()
            .copied()
            .filter(|&value| !value.is_param() && self.tag(value) == TirTag::Match)
            .collect();
        for match_inst in matches {
            self.extend_token_values(match_inst, None, values);
        }
    }

    pub(crate) fn ancestors(&self, target: ValueId) -> Vec<ValueId> {
        let mut ancestors: Vec<_> = (1..self.flow.values().len() as u32)
            .map(ValueId::from_raw)
            .filter(|&candidate| {
                candidate != target
                    && self.is_construct(candidate)
                    && self.contains(candidate, target)
            })
            .collect();
        ancestors.sort_by_key(|&value| (self.flow.order_of(value).unwrap_or(0), value.raw()));
        ancestors
    }

    pub(crate) fn outermost_branch_of(&self, target: ValueId) -> Option<ValueId> {
        self.ancestors(target).first().copied()
    }

    pub(crate) fn innermost_branch_of(&self, target: ValueId) -> Option<ValueId> {
        self.ancestors(target).last().copied()
    }

    pub(crate) fn outermost_loop_of(&self, target: ValueId) -> Option<ValueId> {
        self.ancestors(target)
            .into_iter()
            .find(|&value| matches!(self.tag(value), TirTag::WhileLoop | TirTag::ForRange))
    }

    pub(crate) fn innermost_loop_of(&self, target: ValueId) -> Option<ValueId> {
        self.ancestors(target)
            .into_iter()
            .rev()
            .find(|&value| matches!(self.tag(value), TirTag::WhileLoop | TirTag::ForRange))
    }

    pub(crate) fn enclosing_if_main_cond(&self, target: ValueId) -> Option<ValueId> {
        self.ancestors(target)
            .into_iter()
            .filter(|&value| self.tag(value) == TirTag::IfStmt)
            .find(|&value| {
                let cond = self.flow.values().if_stmt_view(value).cond;
                self.contains(cond, target)
            })
    }

    fn is_divergence(&self, value: ValueId) -> bool {
        !value.is_param()
            && matches!(
                self.tag(value),
                TirTag::Return | TirTag::ReturnVoid | TirTag::Break | TirTag::Continue
            )
    }

    pub(crate) fn may_return(&self, root: ValueId) -> bool {
        let mut values = HashSet::new();
        self.collect(root, &mut values);
        values.into_iter().any(|value| {
            self.is_divergence(value)
                && matches!(self.tag(value), TirTag::Return | TirTag::ReturnVoid)
        })
    }

    pub(crate) fn normally_completing(&self, root: ValueId) -> bool {
        let mut values = HashSet::new();
        self.collect(root, &mut values);
        values.into_iter().all(|value| !self.is_divergence(value))
    }

    pub(crate) fn if_may_fall_through(&self, if_inst: ValueId) -> bool {
        let arms = self.flow.branch_arm_blocks(if_inst);
        let join = arms.join;
        let mut entries = vec![arms.then_block, arms.else_block];
        entries.extend(
            arms.elif_blocks
                .iter()
                .filter_map(|&block| match self.flow.term(block) {
                    Terminator::Branch { then_, .. } => Some(*then_),
                    _ => None,
                }),
        );
        entries.into_iter().any(|entry| {
            let mut stack = vec![entry];
            let mut seen = HashSet::new();
            while let Some(block) = stack.pop() {
                if block == join {
                    return true;
                }
                if !seen.insert(block) {
                    continue;
                }
                stack.extend_from_slice(self.region_successors(block));
            }
            false
        })
    }

    pub(crate) fn path_to(&self, target: ValueId) -> HashSet<ValueId> {
        let Some(target_block) = self
            .flow
            .step_block_of(target)
            .or_else(|| self.flow.term_block_of(target))
        else {
            return HashSet::from([target]);
        };
        let mut blocks = HashSet::new();
        let mut stack = vec![target_block];
        while let Some(block) = stack.pop() {
            if !blocks.insert(block) {
                continue;
            }
            for &predecessor in self.flow.predecessors(block) {
                if !matches!(
                    self.flow.term(predecessor),
                    Terminator::Backedge { .. }
                        | Terminator::Break { .. }
                        | Terminator::Continue { .. }
                ) {
                    stack.push(predecessor);
                }
            }
        }
        let target_order = self.flow.order_of(target).unwrap_or(u32::MAX);
        let mut values = HashSet::new();
        for &block in &blocks {
            values.extend(
                self.flow
                    .block_steps(block)
                    .iter()
                    .map(|step| step.inst)
                    .filter(|value| {
                        block != target_block
                            || self.flow.order_of(*value).unwrap_or(0) <= target_order
                    }),
            );
            values.extend(self.flow.term_payload(block));
        }
        let matches: Vec<_> = values
            .iter()
            .copied()
            .filter(|&value| !value.is_param() && self.tag(value) == TirTag::Match)
            .collect();
        for match_inst in matches {
            let Some(switch_block) = self.flow.term_block_of(match_inst) else {
                continue;
            };
            let Terminator::Switch { arms, .. } = self.flow.term(switch_block) else {
                continue;
            };
            for (arm_index, raw) in arms.as_range().enumerate() {
                if blocks.contains(&BlockId(self.flow.extra[raw])) {
                    self.extend_token_values(match_inst, Some(arm_index), &mut values);
                }
            }
        }
        values.insert(target);
        values
    }

    pub(crate) fn loop_body_values(&self, loop_inst: ValueId) -> HashSet<ValueId> {
        let Some(preheader) = self.flow.term_block_of(loop_inst) else {
            return HashSet::new();
        };
        let header = match self.flow.term(preheader) {
            Terminator::While { header, .. } | Terminator::For { header, .. } => *header,
            _ => return HashSet::new(),
        };
        let mut tests = vec![header];
        let mut seen_tests = HashSet::new();
        let Some((body, exit, test)) = (loop {
            let Some(candidate) = tests.pop() else {
                break None;
            };
            if !seen_tests.insert(candidate) {
                continue;
            }
            match self.flow.term(candidate) {
                Terminator::WhileTest {
                    loop_inst: id,
                    body,
                    exit,
                    ..
                }
                | Terminator::ForTest {
                    loop_inst: id,
                    body,
                    exit,
                    ..
                } if *id == loop_inst => {
                    break Some((*body, *exit, candidate));
                }
                _ => tests.extend_from_slice(self.flow.successors(candidate)),
            }
        }) else {
            return HashSet::new();
        };
        let mut blocks = HashSet::new();
        let mut stack = vec![body];
        while let Some(block) = stack.pop() {
            if block == exit || block == test || !blocks.insert(block) {
                continue;
            }
            stack.extend_from_slice(self.region_successors(block));
        }
        let mut values = HashSet::new();
        for block in blocks {
            values.extend(self.flow.block_steps(block).iter().map(|step| step.inst));
            values.extend(self.flow.term_payload(block));
        }
        self.extend_nested_token_values(&mut values);
        values
    }

    pub(crate) fn match_arm_values(
        &self,
        match_inst: ValueId,
        arm_index: usize,
    ) -> HashSet<ValueId> {
        let Some(block) = self.flow.term_block_of(match_inst) else {
            return HashSet::new();
        };
        let Terminator::Switch { arms, join, .. } = self.flow.term(block) else {
            return HashSet::new();
        };
        let Some(&raw) = self.flow.extra.get(arms.as_range().start + arm_index) else {
            return HashSet::new();
        };
        let mut blocks = HashSet::new();
        let mut stack = vec![BlockId(raw)];
        while let Some(candidate) = stack.pop() {
            if Some(candidate) == *join || !blocks.insert(candidate) {
                continue;
            }
            stack.extend_from_slice(self.region_successors(candidate));
        }
        let mut values = HashSet::new();
        for candidate in blocks {
            values.extend(
                self.flow
                    .block_steps(candidate)
                    .iter()
                    .map(|step| step.inst),
            );
            values.extend(self.flow.term_payload(candidate));
        }
        self.extend_token_values(match_inst, Some(arm_index), &mut values);
        values
    }

    fn has_assignment_ancestor(&self, value: ValueId) -> bool {
        let mut current = value;
        loop {
            let Some(parent) = self.flow.parent_of(current) else {
                return false;
            };
            if self.tag(parent) == TirTag::Assign {
                return true;
            }
            current = parent;
        }
    }

    pub(crate) fn following_assignments(&self, loop_inst: ValueId) -> Vec<ValueId> {
        let Some(mut block) = self.boundary(loop_inst) else {
            return Vec::new();
        };
        let mut assignments = Vec::new();
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(block) {
                break;
            }
            for step in self.flow.block_steps(block) {
                let root = self.flow.parent_of(step.inst).is_none_or(|parent| {
                    self.flow.step_of(parent).is_none() && self.flow.term_block_of(parent).is_none()
                });
                if !root {
                    continue;
                }
                if self.tag(step.inst) == TirTag::Assign {
                    assignments.push(step.inst);
                } else {
                    return assignments;
                }
            }
            match self.flow.term(block) {
                Terminator::Goto { target } => block = *target,
                Terminator::Switch {
                    match_inst,
                    join: Some(join),
                    ..
                } if self.has_assignment_ancestor(*match_inst) => {
                    block = *join;
                }
                _ => break,
            }
        }
        assignments
    }

    pub(crate) fn declared_before(&self, binding: BindingId, stop: ValueId) -> bool {
        let Some(place) = self.flow.resolve(binding).map(|id| self.flow.place(id)) else {
            return false;
        };
        let declaration = match place {
            ryo_core::flow::Place::Param { .. } => return true,
            ryo_core::flow::Place::Local { decl, .. }
            | ryo_core::flow::Place::Token { inst: decl, .. }
            | ryo_core::flow::Place::LoopVar {
                loop_inst: decl, ..
            } => *decl,
            _ => return false,
        };
        self.flow.order_of(declaration).unwrap_or(0) < self.flow.order_of(stop).unwrap_or(0)
    }

    pub(crate) fn last_body_value(&self) -> Option<ValueId> {
        (1..self.flow.values().len() as u32)
            .map(ValueId::from_raw)
            .filter(|&value| {
                self.flow.parent_of(value).is_none()
                    && !self.nested_values().contains(&value)
                    && (self.flow.step_of(value).is_some()
                        || self.flow.term_block_of(value).is_some())
            })
            .max_by_key(|&value| (self.flow.order_of(value).unwrap_or(0), value.raw()))
    }

    pub(crate) fn bound_sites(
        &self,
        mut predicate: impl FnMut(ValueId) -> bool,
    ) -> Vec<(ValueId, ValueId)> {
        let mut sites = Vec::new();
        for block in self.flow.forward_order() {
            for step in self.flow.block_steps(block) {
                if self.match_nested_values().contains(&step.inst) {
                    continue;
                }
                let value = match self.tag(step.inst) {
                    TirTag::VarDecl => self.flow.values().var_decl_view(step.inst).initializer,
                    TirTag::Assign => self.flow.values().assign_view(step.inst).value,
                    _ => continue,
                };
                if predicate(value) {
                    sites.push((step.inst, value));
                }
            }
        }
        sites.sort_by_key(|&(site, _)| self.flow.order_of(site).unwrap_or(0));
        sites
    }
}
