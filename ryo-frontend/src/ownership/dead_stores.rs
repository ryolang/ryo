//! Flow-sensitive dead-store analysis over lexical binding homes and store generations.

use super::FlowRegions;
#[cfg(test)]
use super::collect_loop_nesting;
use super::{
    DeadStoreEntry, Dominators, LoopNesting, Owner, RegionStop, UNTRACKED_PLACE, collect_region,
    flow_owner_place, loop_test_block, needs_tracking, parameter_owner_place,
};
use ryo_core::flow::ValueId;
use ryo_core::flow::{BlockId, Flow, Place, PlaceId, Terminator};
use ryo_core::tir::{ParamMode, TirTag};
use ryo_core::types::InternPool;
use std::collections::HashMap;

#[cfg(test)]
thread_local! {
    static READ_ANALYSIS_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(bits: usize) -> Self {
        Self {
            words: vec![0; bits.div_ceil(64)],
        }
    }

    fn insert(&mut self, bit: u32) {
        let word = bit as usize / 64;
        if self.words.len() <= word {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1_u64 << (bit % 64);
    }

    fn remove(&mut self, bit: u32) {
        if let Some(word) = self.words.get_mut(bit as usize / 64) {
            *word &= !(1_u64 << (bit % 64));
        }
    }

    fn contains(&self, bit: u32) -> bool {
        self.words
            .get(bit as usize / 64)
            .is_some_and(|word| word & (1_u64 << (bit % 64)) != 0)
    }

    fn union_with(&mut self, other: &Self) {
        self.words
            .resize(self.words.len().max(other.words.len()), 0);
        for (word, rhs) in self.words.iter_mut().zip(&other.words) {
            *word |= rhs;
        }
    }

    fn difference_with(&mut self, other: &Self) {
        for (word, rhs) in self.words.iter_mut().zip(&other.words) {
            *word &= !rhs;
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(u32) -> bool) {
        for (word_index, word) in self.words.iter_mut().enumerate() {
            let mut bits = *word;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                let id = (word_index * 64) as u32 + bit;
                if !keep(id) {
                    *word &= !(1_u64 << bit);
                }
                bits &= bits - 1;
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(word, bits)| {
            (0..64).filter_map(move |bit| {
                (bits & (1_u64 << bit) != 0).then_some((word * 64 + bit) as u32)
            })
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct StoreGeneration {
    owner: Owner,
    entry: DeadStoreEntry,
    def_block: Option<BlockId>,
    arm: Option<(ValueId, usize)>,
}

#[derive(Clone, Debug, Default)]
struct BlockTransfer {
    seed: BitSet,
    kill: BitSet,
    generated: BitSet,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreRead {
    None,
    Later,
    Revisit,
}

struct PendingStore {
    entry: DeadStoreEntry,
    unread: Option<DeadStoreEntry>,
    read_on_revisit: bool,
}

#[derive(Default)]
pub(crate) struct DeadStoreAnalysis {
    pending: HashMap<Owner, PendingStore>,
    arm_dead: HashMap<PlaceId, DeadStoreEntry>,
    arm_dead_order: Vec<PlaceId>,
}

impl DeadStoreAnalysis {
    #[cfg(test)]
    pub(crate) fn analyze(regions: &FlowRegions, flow: &Flow, pool: &InternPool) -> Self {
        let nesting = collect_loop_nesting(regions, flow);
        Self::analyze_with_nesting(regions, flow, pool, &nesting)
    }

    pub(crate) fn analyze_with_nesting(
        regions: &FlowRegions,
        flow: &Flow,
        pool: &InternPool,
        nesting: &LoopNesting,
    ) -> Self {
        let (stores, by_home, initial) = collect_stores(regions, flow, pool, nesting);
        let generations = index_generations(regions, &stores);
        let reads = stores_with_later_reads(regions, flow, &stores, nesting);
        if reads.iter().all(|&read| read == StoreRead::Later) {
            return Self::default();
        }
        let transfers = build_transfers(
            regions,
            flow,
            pool,
            &stores,
            &by_home,
            &generations,
            nesting,
        );
        let dominators = Dominators::new(flow);
        let outs = propagate(flow, &stores, &transfers, &initial, &dominators);
        let pending = collect_pending(flow, &stores, &outs, &dominators, &reads);
        let (arm_dead, arm_dead_order) =
            collect_arm_dead(regions, flow, pool, &stores, &generations, &outs, &reads);
        Self {
            pending,
            arm_dead,
            arm_dead_order,
        }
    }

    pub(crate) fn pending(&self) -> impl Iterator<Item = (&Owner, &DeadStoreEntry)> {
        self.pending
            .iter()
            .map(|(owner, store)| (owner, &store.entry))
    }

    pub(crate) fn is_pending(&self, owner: &Owner) -> bool {
        self.pending.contains_key(owner)
    }

    pub(crate) fn unread_for_pending(&self, owner: &Owner) -> Option<DeadStoreEntry> {
        self.pending.get(owner).and_then(|store| store.unread)
    }

    pub(crate) fn reads_on_revisit(&self, owner: &Owner) -> bool {
        self.pending
            .get(owner)
            .is_some_and(|store| store.read_on_revisit)
    }

    pub(crate) fn arm_dead_store(&self, home: PlaceId) -> Option<DeadStoreEntry> {
        self.arm_dead.get(&home).copied()
    }

    pub(crate) fn arm_dead_stores(&self) -> impl Iterator<Item = DeadStoreEntry> + '_ {
        self.arm_dead_order.iter().map(|home| self.arm_dead[home])
    }
}

fn add_store(
    stores: &mut Vec<StoreGeneration>,
    by_home: &mut [Vec<u32>],
    owner: Owner,
    entry: DeadStoreEntry,
    def_block: Option<BlockId>,
    arm: Option<(ValueId, usize)>,
) {
    let id = u32::try_from(stores.len()).expect("store generation index fits u32");
    let home = entry.3;
    stores.push(StoreGeneration {
        owner,
        entry,
        def_block,
        arm,
    });
    by_home[home.0 as usize].push(id);
}

fn kill_home(home: PlaceId, by_home: &[Vec<u32>], transfer: &mut BlockTransfer) {
    for id in &by_home[home.0 as usize] {
        transfer.kill.insert(*id);
        transfer.generated.remove(*id);
    }
}

fn generate_store(id: u32, home: PlaceId, by_home: &[Vec<u32>], transfer: &mut BlockTransfer) {
    for old in &by_home[home.0 as usize] {
        transfer.generated.remove(*old);
    }
    transfer.generated.insert(id);
}

fn collect_stores(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    nesting: &LoopNesting,
) -> (Vec<StoreGeneration>, Vec<Vec<u32>>, BitSet) {
    let mut stores = Vec::new();
    let mut by_home = vec![Vec::new(); flow.places.len()];
    let mut initial = BitSet::new(regions.params().len());

    for (index, param) in regions.params().iter().enumerate() {
        if param.mode == ParamMode::Inout {
            continue;
        }
        let home = flow
            .places
            .iter()
            .enumerate()
            .find_map(|(id, place)| match place {
                Place::Param { index: i, .. } if *i as usize == index => Some(PlaceId(id as u32)),
                _ => None,
            })
            .expect("parameter place");
        let id = stores.len() as u32;
        stores.push(StoreGeneration {
            owner: Owner(home),
            entry: (param.name, param.span, ValueId::param(index), home),
            def_block: None,
            arm: None,
        });
        by_home[home.0 as usize].push(id);
        initial.insert(id);
    }

    for block in flow.forward_order() {
        if let Terminator::Switch {
            match_inst, arms, ..
        } = *flow.term(block)
        {
            let view = regions.match_view(match_inst);
            let token_places = flow.token_places(match_inst);
            let mut token_cursor = 0;
            for (arm_index, arm) in view.arms().enumerate() {
                let arm_block = BlockId(flow.extra[arms.as_range().start + arm_index]);
                for binding in arm.bindings() {
                    if pool.is_copy(binding.ty) {
                        continue;
                    }
                    let home = token_places[token_cursor];
                    token_cursor += 1;
                    add_store(
                        &mut stores,
                        &mut by_home,
                        Owner(home),
                        (
                            regions.binding_name(binding.id),
                            regions.span(match_inst),
                            match_inst,
                            home,
                        ),
                        Some(arm_block),
                        Some((match_inst, arm_index)),
                    );
                }
            }
        }

        for step in flow.block_steps(block) {
            let r = step.inst;
            if regions.inst(r).tag == TirTag::Destructure {
                let view = regions.destructure_view(r);
                let token_places = flow.token_places(r);
                let mut token_cursor = 0;
                for field in &view.fields {
                    let Some(id) = field.bind else {
                        continue;
                    };
                    let home = token_places[token_cursor];
                    token_cursor += 1;
                    if needs_tracking(field.ty, pool) {
                        add_store(
                            &mut stores,
                            &mut by_home,
                            Owner(home),
                            (regions.binding_name(id), regions.span(r), r, home),
                            Some(block),
                            None,
                        );
                    }
                }
            }
            let value = match regions.inst(r).tag {
                TirTag::VarDecl => Some(regions.var_decl_view(r).initializer),
                TirTag::Assign => Some(regions.assign_view(r).value),
                _ => None,
            };
            let (Some(value), Some(write)) = (value, step.facts.write) else {
                continue;
            };
            let home = write.place;
            let inout = matches!(flow.place(home), Place::Param { index, .. } if regions.params()[*index as usize].mode == ParamMode::Inout);
            if inout {
                continue;
            }
            let param_index = value.as_param_index().map(|index| index as usize);
            let value_ty = regions.ty(value);
            let tracked = needs_tracking(value_ty, pool);
            if tracked
                && (param_index.is_some() || regions.inst(value).tag == TirTag::Var)
                && flow
                    .step_of(value)
                    .is_some_and(|step| step.facts.read == Some(home))
            {
                continue;
            }
            let owner = if tracked {
                let loop_carried = param_index.is_none()
                    && regions.inst(value).tag == TirTag::Match
                    && match flow.place(home) {
                        Place::Local { decl, .. } => nesting
                            .ancestors_innermost_first(r)
                            .any(|loop_inst| flow.order_of(*decl) < flow.order_of(loop_inst)),
                        _ => false,
                    };
                if loop_carried || parameter_owner_place(flow, value).is_some() {
                    Owner(home)
                } else {
                    Owner(
                        flow.match_result(value)
                            .or_else(|| flow_owner_place(flow, value))
                            .unwrap_or(UNTRACKED_PLACE),
                    )
                }
            } else {
                Owner(home)
            };
            let name = flow.place(home).name();
            add_store(
                &mut stores,
                &mut by_home,
                owner,
                (name, regions.span(r), r, home),
                Some(block),
                None,
            );
        }
    }
    initial.words.resize(stores.len().div_ceil(64), 0);
    (stores, by_home, initial)
}

fn direct_parameter_homes(flow: &Flow, inst: ValueId) -> Vec<PlaceId> {
    let mut homes = Vec::new();
    flow.values()
        .walk_child_operands(inst, &mut |value| {
            if value.is_param()
                && let Some(home) = parameter_owner_place(flow, value)
            {
                homes.push(home);
            }
            Ok(())
        })
        .expect("verified Flow operands");
    homes
}

fn build_transfers(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    stores: &[StoreGeneration],
    by_home: &[Vec<u32>],
    generations: &[Vec<(PlaceId, u32)>],
    nesting: &LoopNesting,
) -> Vec<BlockTransfer> {
    let mut condition_loops = vec![None; flow.blocks.len()];
    let mut scratch = Vec::new();
    for block in flow.forward_order() {
        let Terminator::While { loop_inst, header } = *flow.term(block) else {
            continue;
        };
        let test = loop_test_block(flow, loop_inst, header);
        let (region, _) = collect_region(flow, &mut scratch, header, |b| {
            RegionStop::Through(test).kind(b)
        });
        for condition_block in region {
            condition_loops[condition_block.0 as usize] = Some(loop_inst);
        }
    }
    let mut transfers = vec![BlockTransfer::default(); flow.blocks.len()];
    for (id, store) in stores.iter().enumerate() {
        if store.arm.is_some() {
            let block = store.def_block.expect("arm store block");
            transfers[block.0 as usize].seed.insert(id as u32);
        }
    }
    for block in flow.forward_order() {
        let transfer = &mut transfers[block.0 as usize];
        for step in flow.block_steps(block) {
            let r = step.inst;
            let mut kill_read = |home: PlaceId| {
                kill_home(home, by_home, transfer);
                if let Some(loop_inst) = condition_loops[block.0 as usize] {
                    for id in &by_home[home.0 as usize] {
                        let store = stores[*id as usize];
                        if nesting
                            .ancestors_innermost_first(store.entry.2)
                            .any(|enclosing| enclosing == loop_inst)
                        {
                            transfer.kill.remove(*id);
                        }
                    }
                }
            };
            if let Some(home) = step
                .facts
                .read
                .filter(|_| !flow.uses_of(step.inst).is_empty())
            {
                kill_read(home);
            }
            for home in direct_parameter_homes(flow, r) {
                kill_read(home);
            }
            if regions.inst(r).tag == TirTag::Destructure {
                let view = regions.destructure_view(r);
                let token_places = flow.token_places(r);
                let mut token_cursor = 0;
                for field in &view.fields {
                    if field.bind.is_none() {
                        continue;
                    }
                    let home = token_places[token_cursor];
                    token_cursor += 1;
                    if let Some(id) = generation_at(generations, r, home) {
                        generate_store(id, home, by_home, transfer);
                    }
                }
            }
            let home = match regions.inst(r).tag {
                TirTag::VarDecl | TirTag::Assign => step.facts.write.map(|write| write.place),
                _ => None,
            };
            let Some(home) = home else {
                continue;
            };
            kill_home(home, by_home, transfer);
            let inout = matches!(flow.place(home), Place::Param { index, .. } if regions.params()[*index as usize].mode == ParamMode::Inout);
            let self_assignment = regions.inst(r).tag == TirTag::Assign && {
                let value = regions.assign_view(r).value;
                needs_tracking(regions.ty(value), pool)
                    && (flow
                        .step_of(value)
                        .is_some_and(|value_step| value_step.facts.read == Some(home))
                        || parameter_owner_place(flow, value) == Some(home))
            };
            if !inout && !self_assignment {
                let id =
                    generation_at(generations, r, home).expect("collected assignment generation");
                generate_store(id, home, by_home, transfer);
            }
        }
    }
    let words = stores.len().div_ceil(64);
    for transfer in &mut transfers {
        transfer.seed.words.resize(words, 0);
        transfer.kill.words.resize(words, 0);
        transfer.generated.words.resize(words, 0);
    }
    transfers
}

fn index_generations(
    regions: &FlowRegions,
    stores: &[StoreGeneration],
) -> Vec<Vec<(PlaceId, u32)>> {
    let mut table = vec![Vec::new(); regions.len()];
    for (id, store) in stores.iter().enumerate() {
        if !store.entry.2.is_param() {
            table[store.entry.2.index()].push((store.entry.3, id as u32));
        }
    }
    table
}

fn generation_at(
    generations: &[Vec<(PlaceId, u32)>],
    inst: impl Into<ValueId>,
    home: PlaceId,
) -> Option<u32> {
    let inst = inst.into();
    generations[inst.index()]
        .iter()
        .find_map(|(candidate, id)| (*candidate == home).then_some(*id))
}

fn store_dominates(store: StoreGeneration, block: BlockId, dominators: &Dominators) -> bool {
    store
        .def_block
        .is_none_or(|def| dominators.dominates(def, block))
}

fn propagate(
    flow: &Flow,
    stores: &[StoreGeneration],
    transfers: &[BlockTransfer],
    initial: &BitSet,
    dominators: &Dominators,
) -> Vec<BitSet> {
    let mut top = BitSet::new(stores.len());
    for id in 0..stores.len() as u32 {
        top.insert(id);
    }
    let mut outs = vec![top; flow.blocks.len()];
    let mut output = BitSet::new(stores.len());
    let cap = 4 * (flow.blocks.len() + stores.len() + 1);
    for _ in 0..cap {
        let mut changed = false;
        for block in flow.forward_order() {
            if block == flow.entry {
                output.clone_from(initial);
            } else {
                join_predecessors(flow, block, stores, &outs, dominators, &mut output);
            }
            let transfer = &transfers[block.0 as usize];
            output.union_with(&transfer.seed);
            output.difference_with(&transfer.kill);
            output.union_with(&transfer.generated);
            if output != outs[block.0 as usize] {
                outs[block.0 as usize].clone_from(&output);
                changed = true;
            }
        }
        if !changed {
            return outs;
        }
    }
    unreachable!("dead-store fixed point did not converge");
}

fn join_predecessors(
    flow: &Flow,
    block: BlockId,
    stores: &[StoreGeneration],
    outs: &[BitSet],
    dominators: &Dominators,
    output: &mut BitSet,
) {
    let preds: Vec<_> = flow
        .predecessors(block)
        .iter()
        .copied()
        .filter(|pred| !flow.blocks[pred.0 as usize].unreachable && dominators.is_reachable(*pred))
        .collect();
    if preds.is_empty() {
        output.words.fill(0);
        return;
    }
    output.clone_from(&outs[preds[0].0 as usize]);
    for pred in &preds[1..] {
        output.union_with(&outs[pred.0 as usize]);
    }
    if preds.len() == 1 {
        return;
    }
    output.retain(|id| {
        !store_dominates(stores[id as usize], block, dominators)
            || preds.iter().all(|pred| outs[pred.0 as usize].contains(id))
    });
}

fn collect_pending(
    flow: &Flow,
    stores: &[StoreGeneration],
    outs: &[BitSet],
    dominators: &Dominators,
    reads: &[StoreRead],
) -> HashMap<Owner, PendingStore> {
    let terminals: Vec<_> = flow
        .forward_order()
        .filter(|&block| flow.successors(block).is_empty())
        .collect();
    let live_terminals: Vec<_> = terminals
        .iter()
        .copied()
        .filter(|block| !flow.blocks[block.0 as usize].unreachable)
        .collect();
    let mut union = BitSet::new(stores.len());
    for &block in &live_terminals {
        union.union_with(&outs[block.0 as usize]);
    }
    let mut pending = HashMap::new();
    for id in union.iter() {
        let store = stores[id as usize];
        let read = reads[id as usize];
        if store.arm.is_some() || read == StoreRead::Later {
            continue;
        }
        let dominates_all = !live_terminals.is_empty()
            && live_terminals
                .iter()
                .all(|&block| store_dominates(store, block, dominators));
        let survives = !dominates_all
            || live_terminals
                .iter()
                .all(|block| outs[block.0 as usize].contains(id));
        if survives {
            // The final iteration can still leave a value to release.
            let unread = (read == StoreRead::None).then_some(store.entry);
            let pending = pending.entry(store.owner).or_insert(PendingStore {
                entry: store.entry,
                unread,
                read_on_revisit: read == StoreRead::Revisit,
            });
            pending.entry = store.entry;
            pending.read_on_revisit = read == StoreRead::Revisit;
            if pending.unread.is_none() {
                pending.unread = unread;
            }
        }
    }
    pending
}

#[derive(Default)]
struct ReplacementReads {
    assignments: Vec<(usize, BlockId, u32)>,
    last_reads: HashMap<BlockId, u32>,
}

fn stores_with_later_reads(
    regions: &FlowRegions,
    flow: &Flow,
    stores: &[StoreGeneration],
    nesting: &LoopNesting,
) -> Vec<StoreRead> {
    let mut replacements = HashMap::<PlaceId, ReplacementReads>::new();
    for (index, store) in stores.iter().enumerate() {
        let (_, _, site, home) = store.entry;
        if let Some(block) = store.def_block
            && regions.inst(site).tag == TirTag::Assign
        {
            let order = flow.order_of(site).unwrap_or(0);
            replacements
                .entry(home)
                .or_default()
                .assignments
                .push((index, block, order));
        }
    }

    let mut last_read_orders = vec![0; flow.places.len()];
    for block in flow
        .forward_order()
        .filter(|block| !flow.blocks[block.0 as usize].unreachable)
    {
        #[cfg(test)]
        READ_ANALYSIS_VISITS.set(READ_ANALYSIS_VISITS.get() + 1);
        for step in flow.block_steps(block) {
            let order = flow.order_of(step.inst).unwrap_or(0);
            let mut record_read = |home: PlaceId| {
                let last = &mut last_read_orders[home.0 as usize];
                *last = (*last).max(order);
                if let Some(replacement) = replacements.get_mut(&home) {
                    let last = replacement.last_reads.entry(block).or_default();
                    *last = (*last).max(order);
                }
            };
            if let Some(home) = step
                .facts
                .read
                .filter(|_| !flow.uses_of(step.inst).is_empty())
            {
                record_read(home);
            }
            for home in direct_parameter_homes(flow, step.inst) {
                record_read(home);
            }
        }
    }

    let mut reads: Vec<_> = stores
        .iter()
        .map(|store| {
            let (_, _, site, home) = store.entry;
            if last_read_orders[home.0 as usize] > flow.order_of(site).unwrap_or(0) {
                StoreRead::Later
            } else {
                StoreRead::None
            }
        })
        .collect();

    if replacements.is_empty() {
        return reads;
    }
    let mut visited = vec![None; flow.blocks.len()];
    let mut pending = Vec::new();
    let mut unresolved = HashMap::<BlockId, Vec<(usize, u32)>>::new();
    let mut read_seeds = Vec::new();
    for (home, replacement) in replacements {
        unresolved.clear();
        let mut read_floor = u32::MAX;
        for (index, block, order) in replacement.assignments {
            if replacement
                .last_reads
                .get(&block)
                .is_some_and(|&last| last > order)
            {
                continue;
            }
            reads[index] = StoreRead::None;
            let site = stores[index].entry.2;
            let floor = if nesting.depth_of(site) == 0 {
                order
            } else {
                // A loop can revisit reads emitted before the assignment.
                flow.order_of(nesting.ancestor_at_depth(site, 0))
                    .unwrap_or(0)
                    .min(order)
            };
            if last_read_orders[home.0 as usize] > floor {
                unresolved.entry(block).or_default().push((index, order));
                read_floor = read_floor.min(floor);
            }
        }
        if unresolved.is_empty() {
            continue;
        }

        let declaration_block = match flow.place(home) {
            Place::Local { decl, .. } => flow.step_block_of(*decl),
            _ => None,
        };
        read_seeds.clear();
        read_seeds.extend(
            replacement
                .last_reads
                .into_iter()
                .filter(|&(block, order)| Some(block) != declaration_block && order > read_floor),
        );
        read_seeds.sort_unstable_by_key(|&(_, order)| order);
        'reads: for &(read_block, order) in read_seeds.iter().rev() {
            // Start at a predecessor. An earlier read in the same block
            // needs a path around the loop to follow the assignment.
            pending.extend_from_slice(flow.predecessors(read_block));
            while let Some(block) = pending.pop() {
                #[cfg(test)]
                READ_ANALYSIS_VISITS.set(READ_ANALYSIS_VISITS.get() + 1);
                let index = block.0 as usize;
                if flow.blocks[index].unreachable || visited[index] == Some(home) {
                    continue;
                }
                visited[index] = Some(home);
                if let Some(assignments) = unresolved.remove(&block) {
                    for (index, assignment_order) in assignments {
                        reads[index] = if order > assignment_order {
                            StoreRead::Later
                        } else {
                            StoreRead::Revisit
                        };
                    }
                    if unresolved.is_empty() {
                        pending.clear();
                        break 'reads;
                    }
                }
                // A declaration starts a new lifetime for this binding.
                // Keep the conservative search across replacement writes.
                if Some(block) != declaration_block {
                    pending.extend_from_slice(flow.predecessors(block));
                }
            }
        }
    }
    reads
}

fn collect_arm_dead(
    regions: &FlowRegions,
    flow: &Flow,
    pool: &InternPool,
    stores: &[StoreGeneration],
    generations: &[Vec<(PlaceId, u32)>],
    outs: &[BitSet],
    reads: &[StoreRead],
) -> (HashMap<PlaceId, DeadStoreEntry>, Vec<PlaceId>) {
    let mut dead = HashMap::new();
    let mut order = Vec::new();
    let mut scratch = Vec::new();
    for block in flow.forward_order() {
        let Terminator::Switch {
            match_inst,
            arms,
            join,
            ..
        } = *flow.term(block)
        else {
            continue;
        };
        let view = regions.match_view(match_inst);
        let token_places = flow.token_places(match_inst);
        let mut token_cursor = 0;
        for (arm_index, arm) in view.arms().enumerate() {
            let arm_block = BlockId(flow.extra[arms.as_range().start + arm_index]);
            let stop = join.map_or(RegionStop::At(BlockId::NONE), RegionStop::At);
            let (region, reached_join) =
                collect_region(flow, &mut scratch, arm_block, |b| stop.kind(b));
            let arm_exit = region.iter().copied().find(|&b| {
                matches!(
                    flow.term(b),
                    Terminator::Return { .. }
                        | Terminator::ReturnVoid
                        | Terminator::Break { .. }
                        | Terminator::Continue { .. }
                )
            });
            let join_exits: Vec<_> = region
                .iter()
                .copied()
                .filter(|&b| matches!(flow.term(b), Terminator::Goto { target } if Some(*target) == join))
                .collect();
            for binding in arm.bindings() {
                if pool.is_copy(binding.ty) {
                    continue;
                }
                let home = token_places[token_cursor];
                token_cursor += 1;
                let id =
                    generation_at(generations, match_inst, home).expect("match binding generation");
                if reads[id as usize] != StoreRead::None {
                    continue;
                }
                let pending = if reached_join && !join_exits.is_empty() {
                    join_exits
                        .iter()
                        .all(|block| outs[block.0 as usize].contains(id))
                } else {
                    arm_exit.is_some_and(|block| outs[block.0 as usize].contains(id))
                };
                if pending {
                    let entry = stores[id as usize].entry;
                    dead.insert(home, entry);
                    order.push(home);
                }
            }
        }
    }
    (dead, order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ownership::tests::common::check_src_full;
    use ryo_core::diag::DiagCode;

    #[test]
    fn read_on_next_iteration_keeps_assignment_live() {
        let source = "fn run(flag: bool):\n\tmut value = 0\n\tif flag:\n\t\tmut i = 0\n\t\twhile i < 2:\n\t\t\tprint(value)\n\t\t\tvalue = 1\n\t\t\ti += 1\n\telse:\n\t\tprint(value)\n";
        let (diags, _, _, _) = check_src_full(source);
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn continue_reaches_read_on_next_iteration() {
        let source = "fn run():\n\tmut value = 0\n\tfor i in range(0, 2):\n\t\tprint(i)\n\t\tprint(value)\n\t\tvalue = 1\n\t\tcontinue\n";
        let (diags, _, _, _) = check_src_full(source);
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn earlier_read_and_sibling_read_do_not_keep_assignment_live_after_break() {
        let source = "fn run(flag: bool):\n\tmut value = 0\n\tif flag:\n\t\twhile true:\n\t\t\tprint(value)\n\t\t\tvalue = 1\n\t\t\tbreak\n\telse:\n\t\tprint(value)\n";
        let (diags, _, _, _) = check_src_full(source);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, DiagCode::DeadStore);
        assert_eq!(&source[diags[0].span.start..diags[0].span.end], "value = 1");
    }

    #[test]
    fn loop_local_is_initialized_before_the_next_read() {
        let source = "fn run():\n\tfor i in range(0, 2):\n\t\tmut value = 0\n\t\tprint(i)\n\t\tprint(value)\n\t\tvalue = 1\n";
        let (diags, _, _, _) = check_src_full(source);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].code, DiagCode::DeadStore);
        assert_eq!(&source[diags[0].span.start..diags[0].span.end], "value = 1");
    }

    #[test]
    fn branch_assignments_share_read_reachability_work() {
        use std::fmt::Write as _;
        let mut source = String::from("fn run(flag: bool):\n\tmut value = 0\n");
        for value in 1..=96 {
            writeln!(
                source,
                "\tif flag:\n\t\tvalue = {value}\n\telse:\n\t\tassert(value >= 0, \"value\")"
            )
            .unwrap();
        }
        source.push_str("\tassert(value >= 0, \"value\")\n");
        let (_, _, tirs, context) = check_src_full(&source);
        let pool = context.pool();
        let flow = Flow::build(&tirs[0], pool);

        READ_ANALYSIS_VISITS.set(0);
        let analysis = DeadStoreAnalysis::analyze(&FlowRegions::new(&flow), &flow, pool);
        assert_eq!(analysis.pending().count(), 0, "the final read is reachable");
        let visits = READ_ANALYSIS_VISITS.get();
        assert!(
            visits <= 4 * flow.blocks.len(),
            "{visits} read-analysis visits for {} blocks",
            flow.blocks.len()
        );
    }

    fn assert_independent_assignment_read_work(separate_read_block: bool) {
        use std::fmt::Write as _;
        let mut source = String::from("fn noop():\n\treturn\nfn run(flag: bool):\n");
        for _ in 0..128 {
            source.push_str("\tif flag:\n\t\tnoop()\n");
        }
        for index in 0..128 {
            writeln!(source, "\tmut x{index} = 0\n\tx{index} = 1").unwrap();
        }
        if separate_read_block {
            source.push_str("\tif flag:\n\t\tnoop()\n");
        }
        for index in 0..128 {
            writeln!(source, "\tprint(x{index})").unwrap();
        }
        let (_, _, tirs, context) = check_src_full(&source);
        let pool = context.pool();
        let regions = tirs
            .iter()
            .find(|regions| pool.str(regions.name) == "run")
            .unwrap();
        let flow = Flow::build(regions, pool);

        READ_ANALYSIS_VISITS.set(0);
        let analysis = DeadStoreAnalysis::analyze(&FlowRegions::new(&flow), &flow, pool);
        assert_eq!(analysis.pending().count(), 0);
        let visits = READ_ANALYSIS_VISITS.get();
        assert!(
            visits <= 4 * flow.blocks.len(),
            "{visits} read-analysis visits for {} blocks",
            flow.blocks.len()
        );
    }

    #[test]
    fn independent_assignments_use_same_block_reads() {
        assert_independent_assignment_read_work(false);
    }

    #[test]
    fn independent_assignments_stop_before_the_shared_prefix() {
        assert_independent_assignment_read_work(true);
    }

    #[test]
    fn unreachable_blocks_have_no_dominators() {
        let src = concat!(
            "fn f() -> int:\n",
            "\treturn 0\n",
            "\tif true:\n",
            "\t\tdead = \"then\"\n",
            "\telse:\n",
            "\t\tdead = \"else\"\n",
        );
        let (_, _, tirs, context) = check_src_full(src);
        let pool = context.pool();
        let flow = Flow::build(&tirs[0], pool);
        let dominators = Dominators::new(&flow);
        for block in flow.forward_order() {
            if flow.blocks[block.0 as usize].unreachable {
                assert_eq!(dominators.immediate(block), None, "dead block {block:?}");
            }
        }
    }
}
