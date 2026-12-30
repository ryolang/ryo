use super::cleanup::ReleaseStorage;
use super::fire_points::FirePoint;
use super::{BlockId, DropOp, Flow, Place, PlaceId, Terminator, ValueId, WriteKind};
use crate::ownership::{FunctionSidecar, StorageTransfer};
use crate::tir::TirTag;
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map};
use std::ops::Deref;

#[cfg(test)]
thread_local! {
    static ENTRY_METRICS_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PEAK_ENTRY_RECORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn measure_retained_entries(entries: &[Option<SeatState>]) {
    if !ENTRY_METRICS_ENABLED.with(std::cell::Cell::get) {
        return;
    }
    let records = entries
        .iter()
        .flatten()
        .map(|state| {
            state.current.len()
                + state.read_generations.len()
                + state.uninitialized.len()
                + state.seats.len()
        })
        .sum::<usize>();
    PEAK_ENTRY_RECORDS.with(|peak| peak.set(peak.get().max(records)));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Seat {
    Value(ValueId),
    Home(PlaceId),
    Displaced,
    Transferred,
    Uninitialized,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SeatState {
    current: BTreeMap<PlaceId, BTreeSet<ValueId>>,
    read_generations: BTreeMap<ValueId, BTreeSet<ValueId>>,
    uninitialized: BTreeSet<PlaceId>,
    seats: BTreeMap<ValueId, BTreeSet<Seat>>,
}

#[derive(Debug)]
struct StateHistory<K, V> {
    entries: BTreeMap<K, Vec<(u32, V)>>,
}

impl<K, V> Default for StateHistory<K, V> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

impl<K: Ord, V> StateHistory<K, V> {
    fn record(&mut self, ordinal: u32, key: K, value: V) {
        let history = self.entries.entry(key).or_default();
        if let Some((last_ordinal, last_value)) = history.last_mut()
            && *last_ordinal == ordinal
        {
            *last_value = value;
            return;
        }
        history.push((ordinal, value));
    }

    fn at(&self, key: &K, ordinal: u32) -> Option<&V> {
        let history = self.entries.get(key)?;
        let next = history.partition_point(|(at, _)| *at <= ordinal);
        (next > 0).then(|| &history[next - 1].1)
    }

    fn record_initial(&mut self, key: K, value: V) {
        let history = self.entries.entry(key).or_default();
        if history.first().is_some_and(|(ordinal, _)| *ordinal == 0) {
            return;
        }
        history.insert(0, (0, value));
    }
}

/// Storage visible at each step boundary, recorded only for keys changed by
/// that step. Terminator writes replace the final step's entries at the same
/// ordinal. Read-generation history remains in the working `SeatState`, where
/// later steps consume it.
#[derive(Debug, Default)]
struct BlockStates {
    len: u32,
    parent: Option<u32>,
    current: StateHistory<PlaceId, Option<BTreeSet<ValueId>>>,
    seats: StateHistory<ValueId, Option<BTreeSet<Seat>>>,
    uninitialized: StateHistory<PlaceId, bool>,
}

impl BlockStates {
    fn new(parent: Option<u32>, len: usize) -> Self {
        Self {
            len: len as u32,
            parent,
            ..Self::default()
        }
    }

    fn from_final(
        parent: Option<u32>,
        previous: &SeatState,
        final_state: &SeatState,
        len: usize,
    ) -> Self {
        let mut states = Self::new(parent, len);
        for place in previous
            .current
            .keys()
            .chain(final_state.current.keys())
            .copied()
            .collect::<BTreeSet<_>>()
        {
            if previous.current.get(&place) != final_state.current.get(&place) {
                states
                    .current
                    .record(0, place, final_state.current.get(&place).cloned());
            }
        }
        for value in previous
            .seats
            .keys()
            .chain(final_state.seats.keys())
            .copied()
            .collect::<BTreeSet<_>>()
        {
            if previous.seats.get(&value) != final_state.seats.get(&value) {
                states
                    .seats
                    .record(0, value, final_state.seats.get(&value).cloned());
            }
        }
        for place in previous
            .uninitialized
            .iter()
            .chain(final_state.uninitialized.iter())
            .copied()
            .collect::<BTreeSet<_>>()
        {
            if previous.uninitialized.contains(&place) != final_state.uninitialized.contains(&place)
            {
                states
                    .uninitialized
                    .record(0, place, final_state.uninitialized.contains(&place));
            }
        }
        states
    }

    fn record_initial(&mut self, initial: &TouchedInitial) {
        for (&place, values) in &initial.current {
            self.current.record_initial(place, values.clone());
        }
        for (&value, seats) in &initial.seats {
            self.seats.record_initial(value, seats.clone());
        }
        for (&place, uninitialized) in &initial.uninitialized {
            self.uninitialized.record_initial(place, *uninitialized);
        }
    }

    fn record(&mut self, ordinal: u32, state: &SeatState, touched: &TouchedKeys) {
        for &place in &touched.current {
            self.current
                .record(ordinal, place, state.current.get(&place).cloned());
        }
        for &value in &touched.seats {
            self.seats
                .record(ordinal, value, state.seats.get(&value).cloned());
        }
        for &place in &touched.uninitialized {
            self.uninitialized
                .record(ordinal, place, state.uninitialized.contains(&place));
        }
    }
}

#[derive(Debug, Default)]
struct TouchedKeys {
    current: BTreeSet<PlaceId>,
    seats: BTreeSet<ValueId>,
    uninitialized: BTreeSet<PlaceId>,
}

#[derive(Debug, Default)]
struct TouchedInitial {
    current: BTreeMap<PlaceId, Option<BTreeSet<ValueId>>>,
    seats: BTreeMap<ValueId, Option<BTreeSet<Seat>>>,
    uninitialized: BTreeMap<PlaceId, bool>,
}

struct TrackedState {
    state: SeatState,
    touched: TouchedKeys,
    initial: TouchedInitial,
}

impl TrackedState {
    fn new(state: SeatState) -> Self {
        Self {
            state,
            touched: TouchedKeys::default(),
            initial: TouchedInitial::default(),
        }
    }

    fn record(&mut self, states: &mut BlockStates, ordinal: u32) {
        let touched = std::mem::take(&mut self.touched);
        states.record(ordinal, &self.state, &touched);
    }

    fn into_parts(self) -> (SeatState, TouchedInitial) {
        (self.state, self.initial)
    }

    fn remember_current(&mut self, place: PlaceId) {
        if !self.initial.current.contains_key(&place) {
            let values = self.state.current.get(&place).cloned();
            self.initial.current.insert(place, values);
        }
    }

    fn remember_seats(&mut self, value: ValueId) {
        if !self.initial.seats.contains_key(&value) {
            let seats = self.state.seats.get(&value).cloned();
            self.initial.seats.insert(value, seats);
        }
    }

    fn remember_uninitialized(&mut self, place: PlaceId) {
        if !self.initial.uninitialized.contains_key(&place) {
            let present = self.state.uninitialized.contains(&place);
            self.initial.uninitialized.insert(place, present);
        }
    }

    fn current_entry(
        &mut self,
        place: PlaceId,
    ) -> btree_map::Entry<'_, PlaceId, BTreeSet<ValueId>> {
        self.remember_current(place);
        self.touched.current.insert(place);
        self.state.current.entry(place)
    }

    fn current_insert(&mut self, place: PlaceId, values: BTreeSet<ValueId>) {
        self.remember_current(place);
        self.touched.current.insert(place);
        self.state.current.insert(place, values);
    }

    fn current_remove(&mut self, place: &PlaceId) -> Option<BTreeSet<ValueId>> {
        self.remember_current(*place);
        self.touched.current.insert(*place);
        self.state.current.remove(place)
    }

    fn read_generations_entry(
        &mut self,
        value: ValueId,
    ) -> btree_map::Entry<'_, ValueId, BTreeSet<ValueId>> {
        self.state.read_generations.entry(value)
    }

    fn seats_entry(&mut self, value: ValueId) -> btree_map::Entry<'_, ValueId, BTreeSet<Seat>> {
        self.remember_seats(value);
        self.touched.seats.insert(value);
        self.state.seats.entry(value)
    }

    fn seats_insert(&mut self, value: ValueId, seats: BTreeSet<Seat>) {
        self.remember_seats(value);
        self.touched.seats.insert(value);
        self.state.seats.insert(value, seats);
    }

    fn uninitialized_insert(&mut self, place: PlaceId) {
        self.remember_uninitialized(place);
        self.touched.uninitialized.insert(place);
        self.state.uninitialized.insert(place);
    }

    fn uninitialized_remove(&mut self, place: &PlaceId) {
        self.remember_uninitialized(*place);
        self.touched.uninitialized.insert(*place);
        self.state.uninitialized.remove(place);
    }
}

impl Deref for TrackedState {
    type Target = SeatState;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

struct StateAt<'a> {
    states: &'a BlockStates,
    all_states: &'a [BlockStates],
    ordinal: u32,
}

impl StateAt<'_> {
    fn current(&self, place: &PlaceId) -> Option<&BTreeSet<ValueId>> {
        let mut states = self.states;
        let mut ordinal = self.ordinal;
        loop {
            if let Some(values) = states.current.at(place, ordinal) {
                return values.as_ref();
            }
            let parent = states.parent?;
            ordinal = self.all_states[parent as usize].len.saturating_sub(1);
            states = &self.all_states[parent as usize];
        }
    }

    fn seats(&self, value: &ValueId) -> Option<&BTreeSet<Seat>> {
        let mut states = self.states;
        let mut ordinal = self.ordinal;
        loop {
            if let Some(seats) = states.seats.at(value, ordinal) {
                return seats.as_ref();
            }
            let parent = states.parent?;
            ordinal = self.all_states[parent as usize].len.saturating_sub(1);
            states = &self.all_states[parent as usize];
        }
    }

    fn uninitialized_contains(&self, place: &PlaceId) -> bool {
        let mut states = self.states;
        let mut ordinal = self.ordinal;
        loop {
            if let Some(present) = states.uninitialized.at(place, ordinal) {
                return *present;
            }
            let Some(parent) = states.parent else {
                return false;
            };
            ordinal = self.all_states[parent as usize].len.saturating_sub(1);
            states = &self.all_states[parent as usize];
        }
    }
}

#[derive(Default)]
struct Relevance {
    values: BTreeSet<ValueId>,
    places: BTreeSet<PlaceId>,
    steps: BTreeSet<ValueId>,
}

type TransferSites = BTreeMap<ValueId, Vec<StorageTransfer>>;

pub struct SeatAnalysis {
    states: Vec<BlockStates>,
    block_states: Vec<u32>,
    known_targets: BTreeSet<ValueId>,
    value_homes: BTreeSet<PlaceId>,
    unreachable_blocks: BTreeSet<BlockId>,
    associations: BTreeMap<ValueId, BTreeSet<PlaceId>>,
}

impl SeatAnalysis {
    pub fn analyze(flow: &Flow, cleanup: &FunctionSidecar) -> Result<Self, String> {
        let relevance = relevance(flow, cleanup);
        let mut transfer_sites = TransferSites::new();
        for &transfer in &cleanup.transfers {
            transfer_sites
                .entry(transfer.site)
                .or_default()
                .push(transfer);
        }
        let initial = initial_state(flow, &relevance);
        let empty = SeatState::default();
        let mut states = vec![BlockStates::from_final(None, &empty, &initial, 1)];
        let mut state_ids = vec![0; flow.blocks.len()];
        let mut entries: Vec<Option<SeatState>> = vec![None; flow.blocks.len()];
        entries[flow.entry.0 as usize] = Some(initial.clone());
        let mut sparse_entries: Vec<Option<u32>> = (0..flow.blocks.len()).map(|_| None).collect();
        sparse_entries[flow.entry.0 as usize] = Some(0);
        let iterative_cfg = flow.terms.iter().any(|term| {
            matches!(
                term,
                Terminator::While { .. }
                    | Terminator::For { .. }
                    | Terminator::Backedge { .. }
                    | Terminator::Continue { .. }
            )
        });
        let iterative_states = vec![iterative_cfg; flow.blocks.len()];
        let mut pending = VecDeque::new();
        let mut pending_counts = vec![0usize; flow.blocks.len()];
        let mut remaining_predecessors = vec![0usize; flow.blocks.len()];
        let mut processed_once = vec![false; flow.blocks.len()];
        if iterative_cfg {
            // Fixed-point propagation can revisit any block in an iterative CFG.
            pending.push_back(flow.entry);
            pending_counts[flow.entry.0 as usize] = 1;
            for source in (0..flow.blocks.len()).map(|index| BlockId(index as u32)) {
                for &target in flow.successors(source) {
                    remaining_predecessors[target.0 as usize] += 1;
                }
            }
        } else {
            // Topological propagation processes every acyclic predecessor before
            // its successors, so a completed entry has no later merge consumer.
            let mut reachable = vec![false; flow.blocks.len()];
            reachable[flow.entry.0 as usize] = true;
            let mut reachable_count = 1;
            let mut stack = vec![flow.entry];
            while let Some(block) = stack.pop() {
                for &successor in flow.successors(block) {
                    if !reachable[successor.0 as usize] {
                        reachable[successor.0 as usize] = true;
                        reachable_count += 1;
                        stack.push(successor);
                    }
                }
            }
            for source in (0..flow.blocks.len())
                .map(|index| BlockId(index as u32))
                .filter(|block| reachable[block.0 as usize])
            {
                for &target in flow.successors(source) {
                    if reachable[target.0 as usize] {
                        remaining_predecessors[target.0 as usize] += 1;
                    }
                }
            }
            let mut indegree = remaining_predecessors.clone();
            let mut ready = VecDeque::from([flow.entry]);
            let mut scheduled = 0;
            while let Some(block) = ready.pop_front() {
                scheduled += 1;
                pending.push_back(block);
                pending_counts[block.0 as usize] = 1;
                for &successor in flow.successors(block) {
                    if !reachable[successor.0 as usize] {
                        continue;
                    }
                    let predecessor_count = &mut indegree[successor.0 as usize];
                    *predecessor_count -= 1;
                    if *predecessor_count == 0 {
                        ready.push_back(successor);
                    }
                }
            }
            if scheduled != reachable_count {
                return Err("acyclic cleanup seat propagation did not schedule every block".into());
            }
        }
        #[cfg(test)]
        measure_retained_entries(&entries);
        let mut joins = 0usize;
        let value_count = flow.values().len() + flow.values().params().len();
        let join_limit = flow
            .blocks
            .len()
            .saturating_mul(
                flow.places
                    .len()
                    .saturating_mul(value_count)
                    .saturating_add(flow.places.len())
                    .saturating_add(
                        value_count.saturating_mul(
                            value_count
                                .saturating_add(flow.places.len())
                                .saturating_add(3),
                        ),
                    )
                    .saturating_add(1),
            )
            .saturating_add(1);

        while let Some(block) = pending.pop_front() {
            pending_counts[block.0 as usize] -= 1;
            let first_visit = !processed_once[block.0 as usize];
            processed_once[block.0 as usize] = true;
            let entry = entries[block.0 as usize]
                .take()
                .expect("scheduled block has an entry state");
            if remaining_predecessors[block.0 as usize] > 0
                || pending_counts[block.0 as usize] > 0
                || iterative_states[block.0 as usize]
            {
                entries[block.0 as usize] = Some(entry.clone());
            }
            let sparse_entry =
                sparse_entries[block.0 as usize].expect("scheduled block has a sparse entry state");
            let (block_states, final_state) = simulate_block(
                flow,
                cleanup,
                &relevance,
                &transfer_sites,
                block,
                sparse_entry,
                entry,
            )?;
            let block_state = states.len() as u32;
            states.push(block_states);
            state_ids[block.0 as usize] = block_state;
            sparse_entries[block.0 as usize] = Some(block_state);
            for &successor in flow.successors(block) {
                if first_visit {
                    let remaining = &mut remaining_predecessors[successor.0 as usize];
                    debug_assert!(*remaining > 0, "processed an uncounted Flow edge");
                    *remaining -= 1;
                }
                let edge = edge_state(
                    flow,
                    &relevance,
                    &transfer_sites,
                    block,
                    successor,
                    &final_state,
                )?;
                let slot = &mut entries[successor.0 as usize];
                let sparse_slot = &mut sparse_entries[successor.0 as usize];
                let (next, changed) = match (slot.take(), sparse_slot.take()) {
                    (Some(previous), Some(previous_sparse)) => {
                        let next = merge(previous.clone(), edge);
                        let changed = next != previous;
                        if changed {
                            let sparse =
                                BlockStates::from_final(Some(previous_sparse), &previous, &next, 1);
                            let id = states.len() as u32;
                            states.push(sparse);
                            sparse_slot.replace(id);
                        } else {
                            sparse_slot.replace(previous_sparse);
                        }
                        (next, changed)
                    }
                    (None, None) => {
                        let sparse =
                            BlockStates::from_final(Some(block_state), &final_state, &edge, 1);
                        let id = states.len() as u32;
                        states.push(sparse);
                        sparse_slot.replace(id);
                        (edge, true)
                    }
                    _ => {
                        return Err(format!(
                            "cleanup seat state for {successor:?} was discarded before its final merge"
                        ));
                    }
                };
                if changed
                    || remaining_predecessors[successor.0 as usize] > 0
                    || pending_counts[successor.0 as usize] > 0
                    || iterative_states[successor.0 as usize]
                {
                    *slot = Some(next);
                }
                if changed {
                    joins = joins.saturating_add(1);
                    if joins > join_limit {
                        return Err("cleanup seat analysis did not converge".into());
                    }
                    if iterative_cfg {
                        pending.push_back(successor);
                        pending_counts[successor.0 as usize] += 1;
                    }
                }
            }
            #[cfg(test)]
            measure_retained_entries(&entries);
        }

        for (index, block_state) in state_ids.iter_mut().enumerate() {
            if sparse_entries[index].is_none() {
                let sparse = BlockStates::from_final(
                    None,
                    &empty,
                    &initial,
                    flow.block_steps(BlockId(index as u32)).len() + 1,
                );
                let id = states.len() as u32;
                states.push(sparse);
                *block_state = id;
            }
        }

        let mut known_targets = BTreeSet::new();
        for raw in 1..flow.values().len() as u32 {
            known_targets.insert(ValueId::from_raw(raw));
        }
        for index in 0..flow.values().params().len() {
            known_targets.insert(ValueId::param(index));
        }
        let unreachable_blocks = flow
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| block.unreachable)
            .map(|(index, _)| BlockId(index as u32))
            .collect();
        let mut associations: BTreeMap<ValueId, BTreeSet<PlaceId>> = BTreeMap::new();
        let mut value_homes = BTreeSet::new();
        for (index, _) in flow.places.iter().enumerate() {
            let place = PlaceId(index as u32);
            if flow.place(place).binding_id().is_none() {
                value_homes.insert(place);
            }
            let value = place_value(flow.place(place));
            known_targets.insert(value);
            if matches!(
                flow.place(place),
                Place::Param { .. }
                    | Place::Local { .. }
                    | Place::Token { .. }
                    | Place::LoopVar { .. }
            ) {
                associations.entry(value).or_default().insert(place);
            }
        }
        for step in &flow.steps {
            let Some(write) = step.facts.write else {
                continue;
            };
            let value = match (flow.values().inst(step.inst).tag, write.kind) {
                (TirTag::VarDecl, WriteKind::Init) => {
                    associations
                        .entry(step.inst)
                        .or_default()
                        .insert(write.place);
                    flow.values().var_decl_view(step.inst).initializer
                }
                (TirTag::Assign, WriteKind::Replace) => flow.values().assign_view(step.inst).value,
                _ => continue,
            };
            let parameter_sourced = value.is_param()
                || flow.step_of(value).is_some_and(|step| {
                    step.facts
                        .read
                        .is_some_and(|place| matches!(flow.place(place), Place::Param { .. }))
                });
            if !parameter_sourced {
                associations.entry(value).or_default().insert(write.place);
            }
        }

        Ok(Self {
            states,
            block_states: state_ids,
            known_targets,
            value_homes,
            unreachable_blocks,
            associations,
        })
    }

    fn state_at(&self, point: FirePoint) -> Result<StateAt<'_>, String> {
        let index = self
            .block_states
            .get(point.block.0 as usize)
            .copied()
            .ok_or_else(|| format!("invalid cleanup firing point {point:?}"))?;
        let states = self
            .states
            .get(index as usize)
            .ok_or_else(|| format!("invalid cleanup firing point {point:?}"))?;
        if point.ordinal >= states.len {
            return Err(format!("invalid cleanup firing point {point:?}"));
        }
        Ok(StateAt {
            states,
            all_states: self.states.as_slice(),
            ordinal: point.ordinal,
        })
    }

    pub fn storage_options_at(
        &self,
        point: FirePoint,
        drop: &DropOp,
    ) -> Result<Vec<Option<ReleaseStorage>>, String> {
        let state = self.state_at(point)?;
        if let Some(home) = drop.binding {
            let associated = self
                .associations
                .get(&drop.target)
                .is_some_and(|homes| homes.contains(&home))
                || state
                    .current(&home)
                    .is_some_and(|values| values.contains(&drop.target))
                || state
                    .seats(&drop.target)
                    .is_some_and(|seats| seats.contains(&Seat::Home(home)));
            if !associated {
                return Err(format!(
                    "release target {:?} does not belong to {home:?}",
                    drop.target
                ));
            }
            let mut options = Vec::new();
            if state.uninitialized_contains(&home) {
                options.push(None);
            }
            if state
                .current(&home)
                .is_some_and(|values| !values.is_empty())
            {
                options.push(Some(ReleaseStorage::Binding(home)));
            }
            if options.is_empty() {
                return Err(format!(
                    "release home {home:?} has no generation at {point:?}"
                ));
            }
            return Ok(options);
        }
        let Some(seats) = state.seats(&drop.target) else {
            if self.known_targets.contains(&drop.target) {
                return Ok(vec![if self.unreachable_blocks.contains(&point.block) {
                    Some(ReleaseStorage::Value(drop.target))
                } else {
                    None
                }]);
            }
            return Err(format!(
                "release target {:?} is not live at {point:?}",
                drop.target
            ));
        };
        let mut options = Vec::new();
        for seat in seats {
            let option = match seat {
                Seat::Home(home) if self.value_homes.contains(home) => {
                    Some(ReleaseStorage::Value(drop.target))
                }
                Seat::Home(home) => Some(ReleaseStorage::Binding(*home)),
                Seat::Value(value) if *value == drop.target => {
                    Some(ReleaseStorage::Value(drop.target))
                }
                Seat::Displaced => Some(ReleaseStorage::Value(drop.target)),
                Seat::Transferred | Seat::Uninitialized => None,
                Seat::Value(_) => {
                    return Err(format!(
                        "release target {:?} has foreign value storage",
                        drop.target
                    ));
                }
            };
            if !options.contains(&option) {
                options.push(option);
            }
        }
        if options.is_empty() {
            options.push(None);
        }
        Ok(options)
    }

    pub fn current_generations_at(
        &self,
        point: FirePoint,
        home: PlaceId,
    ) -> Result<BTreeSet<ValueId>, String> {
        let state = self.state_at(point)?;
        Ok(state.current(&home).cloned().unwrap_or_default())
    }

    pub fn release_generations_at(
        &self,
        point: FirePoint,
        home: PlaceId,
        drop: &DropOp,
    ) -> Result<BTreeSet<ValueId>, String> {
        let storage = self.storage_options_at(point, drop)?;
        let mut generations = BTreeSet::new();
        for storage in storage.into_iter().flatten() {
            match storage {
                ReleaseStorage::Binding(binding) if drop.binding.is_some() && binding == home => {
                    generations.extend(self.current_generations_at(point, home)?);
                }
                ReleaseStorage::Binding(_) if drop.binding.is_none() => {
                    generations.insert(drop.target);
                }
                ReleaseStorage::Binding(_) => {}
                ReleaseStorage::Value(value) => {
                    generations.insert(value);
                }
            }
        }
        Ok(generations)
    }
}

fn place_value(place: &Place) -> ValueId {
    match *place {
        Place::Param { index, .. } => ValueId::param(index as usize),
        Place::Local { decl, .. }
        | Place::Token { inst: decl, .. }
        | Place::Temp { producer: decl, .. }
        | Place::MatchResult {
            match_inst: decl, ..
        }
        | Place::LoopVar {
            loop_inst: decl, ..
        }
        | Place::View { producer: decl, .. } => decl,
    }
}

fn seed_read_operand(flow: &Flow, relevance: &mut Relevance, value: ValueId) {
    let Some(read) = flow.step_of(value).and_then(|step| step.facts.read) else {
        return;
    };
    relevance.steps.insert(value);
    relevance.values.insert(value);
    relevance.places.insert(read);
}

fn relevance(flow: &Flow, cleanup: &FunctionSidecar) -> Relevance {
    let mut relevance = Relevance::default();
    for drop in &cleanup.drops {
        relevance.values.insert(drop.target);
        if !drop.target.is_param() {
            relevance.steps.insert(drop.target);
        }
        if let Some(home) = drop.binding {
            relevance.places.insert(home);
        }
    }
    for transfer in &cleanup.transfers {
        relevance.places.insert(transfer.source);
        relevance.values.insert(transfer.target);
        relevance.steps.insert(transfer.site);
        flow.values()
            .walk_child_operands(transfer.site, &mut |value| {
                seed_read_operand(flow, &mut relevance, value);
                Ok(())
            })
            .expect("verified Flow operands");
        if flow.values().inst(transfer.site).tag == TirTag::Match {
            for argument in &flow.join_args {
                if flow
                    .step_of(argument.value)
                    .is_some_and(|step| step.facts.read == Some(transfer.source))
                {
                    seed_read_operand(flow, &mut relevance, argument.value);
                }
            }
        }
    }
    for (slot, target) in cleanup
        .free_on_reassign
        .iter()
        .chain(&cleanup.field_free_on_reassign)
        .enumerate()
    {
        if let Some(target) = target {
            relevance.values.insert(*target);
            relevance.steps.insert(ValueId::from_raw(slot as u32));
        }
    }
    for (index, place) in flow.places.iter().enumerate() {
        if relevance.values.contains(&place_value(place)) {
            relevance.places.insert(PlaceId(index as u32));
        }
    }
    for _ in 0..2 {
        for step in &flow.steps {
            let write_value = match (flow.values().inst(step.inst).tag, step.facts.write) {
                (TirTag::VarDecl, Some(write)) if write.kind == WriteKind::Init => {
                    Some(flow.values().var_decl_view(step.inst).initializer)
                }
                (TirTag::Assign, Some(write)) if write.kind == WriteKind::Replace => {
                    Some(flow.values().assign_view(step.inst).value)
                }
                _ => None,
            };
            let read_relevant = step
                .facts
                .read
                .is_some_and(|place| relevance.places.contains(&place));
            let write_relevant = step
                .facts
                .write
                .is_some_and(|write| relevance.places.contains(&write.place));
            let value_relevant = write_value.is_some_and(|value| relevance.values.contains(&value));
            if relevance.values.contains(&step.inst)
                || read_relevant
                || write_relevant
                || value_relevant
            {
                relevance.steps.insert(step.inst);
                relevance.values.insert(step.inst);
                if let Some(read) = step.facts.read {
                    relevance.places.insert(read);
                }
                if let Some(write) = step.facts.write {
                    relevance.places.insert(write.place);
                }
                if let Some(value) = write_value {
                    relevance.values.insert(value);
                }
            }
        }
        for (index, place) in flow.places.iter().enumerate() {
            if relevance.places.contains(&PlaceId(index as u32)) {
                relevance.values.insert(place_value(place));
            }
        }
    }
    relevance
}

fn initial_state(flow: &Flow, relevance: &Relevance) -> SeatState {
    let mut state = SeatState::default();
    for (index, place) in flow.places.iter().enumerate() {
        let place_id = PlaceId(index as u32);
        match *place {
            Place::Param { index, .. } => {
                let value = ValueId::param(index as usize);
                if relevance.places.contains(&place_id) || relevance.values.contains(&value) {
                    state.current.entry(place_id).or_default().insert(value);
                    state
                        .seats
                        .entry(value)
                        .or_default()
                        .insert(Seat::Home(place_id));
                }
            }
            Place::Local { .. }
            | Place::LoopVar { .. }
            | Place::Token { .. }
            | Place::MatchResult { .. } => {
                if relevance.places.contains(&place_id) {
                    state.uninitialized.insert(place_id);
                }
            }
            Place::Temp { .. } | Place::View { .. } => {}
        }
    }
    state
}

fn simulate_block(
    flow: &Flow,
    cleanup: &FunctionSidecar,
    relevance: &Relevance,
    transfer_sites: &TransferSites,
    block: BlockId,
    parent: u32,
    state: SeatState,
) -> Result<(BlockStates, SeatState), String> {
    let steps = flow.block_steps(block);
    let mut state = TrackedState::new(state);
    let mut states = BlockStates::new(Some(parent), steps.len() + 1);
    for (index, step) in steps.iter().enumerate() {
        process_step(
            flow,
            cleanup,
            relevance,
            transfer_sites,
            &mut state,
            step.inst,
        )?;
        state.record(&mut states, index as u32 + 1);
    }
    process_terminator(flow, transfer_sites, block, &mut state)?;
    state.record(&mut states, steps.len() as u32);
    let (final_state, initial) = state.into_parts();
    states.record_initial(&initial);
    Ok((states, final_state))
}

fn process_step(
    flow: &Flow,
    cleanup: &FunctionSidecar,
    relevance: &Relevance,
    transfer_sites: &TransferSites,
    state: &mut TrackedState,
    inst: ValueId,
) -> Result<(), String> {
    if !relevance.steps.contains(&inst) {
        return Ok(());
    }
    if let Some(read) = flow.step_of(inst).and_then(|step| step.facts.read) {
        let generations = state.current.get(&read).cloned().unwrap_or_default();
        state
            .read_generations_entry(inst)
            .or_default()
            .extend(generations);
    }
    if flow.temp_of(inst).is_some() {
        state.seats_insert(inst, BTreeSet::from([Seat::Value(inst)]));
    }
    let tag = flow.values().inst(inst).tag;
    if tag == TirTag::Destructure {
        for &token in flow.token_places(inst) {
            let value = place_value(flow.place(token));
            state.current_entry(token).or_default().insert(value);
            state.uninitialized_remove(&token);
            seat_new_home(state, value, token);
        }
    }
    let mut destination = None;
    let mut transferred_read = None;
    if let Some(write) = flow.step_of(inst).and_then(|step| step.facts.write)
        && matches!(write.kind, WriteKind::Init | WriteKind::Replace)
        && !matches!(flow.place(write.place), Place::View { .. })
        && !initializer_is_view(flow, inst, tag)
    {
        destination = Some(write.place);
        let value = match (tag, write.kind) {
            (TirTag::VarDecl, WriteKind::Init) => flow.values().var_decl_view(inst).initializer,
            (TirTag::Assign, WriteKind::Replace) => flow.values().assign_view(inst).value,
            _ => {
                return Err(format!(
                    "Flow write {inst:?} does not match its storage operation"
                ));
            }
        };
        if flow
            .step_of(value)
            .is_some_and(|step| step.facts.read.is_some())
        {
            transferred_read = Some(value);
        }
        let parameter_sourced = value.is_param()
            || flow.step_of(value).is_some_and(|step| {
                step.facts
                    .read
                    .is_some_and(|place| matches!(flow.place(place), Place::Param { .. }))
            });
        let destination_value = if parameter_sourced
            && write.kind == WriteKind::Replace
            && saved_read_outlives_write(flow, write.place, inst)
        {
            inst
        } else {
            place_value(flow.place(write.place))
        };
        let self_seat = flow
            .step_of(value)
            .and_then(|step| step.facts.read)
            .is_some_and(|place| place == write.place);
        let mut generations = if parameter_sourced {
            BTreeSet::from([destination_value])
        } else {
            value_generations(flow, state, value)
        };
        if write.kind == WriteKind::Replace && !self_seat {
            let released = cleanup
                .free_on_reassign
                .get(inst.index())
                .is_some_and(|target| target.is_some());
            let old = state.current_remove(&write.place).unwrap_or_default();
            for generation in old {
                retire_home(
                    state,
                    generation,
                    write.place,
                    if released {
                        Retirement::Transferred
                    } else {
                        Retirement::Displaced
                    },
                );
            }
        }
        if write.kind == WriteKind::Init {
            generations.insert(destination_value);
        }
        state.uninitialized_remove(&write.place);
        state.current_insert(write.place, generations.iter().copied().collect());
        for generation in generations {
            if generation == destination_value
                && (parameter_sourced || write.kind == WriteKind::Init)
            {
                seat_new_home(state, generation, write.place);
            } else {
                seat_home(state, generation, write.place);
            }
        }
    }
    if tag != TirTag::Match {
        for transfer in transfers_at(transfer_sites, inst) {
            let preserve = if matches!(tag, TirTag::VarDecl | TirTag::Assign) {
                destination
            } else {
                None
            };
            let transferred_read =
                transferred_read.or_else(|| transfer_read(flow, state, inst, transfer.target));
            retire_transfer(flow, state, transfer, preserve, transferred_read);
        }
    }
    Ok(())
}

fn transfer_read(
    flow: &Flow,
    state: &SeatState,
    site: ValueId,
    target: ValueId,
) -> Option<ValueId> {
    let has_target = |value: ValueId| {
        flow.step_of(value)
            .is_some_and(|step| step.facts.read.is_some())
            && state
                .read_generations
                .get(&value)
                .is_some_and(|generations| generations.contains(&target))
    };
    let mut transferred = None;
    flow.values()
        .walk_child_operands(site, &mut |value| {
            if transferred.is_none() && has_target(value) {
                transferred = Some(value);
            }
            Ok(())
        })
        .expect("verified Flow operands");
    transferred
}

fn process_terminator(
    flow: &Flow,
    transfer_sites: &TransferSites,
    block: BlockId,
    state: &mut TrackedState,
) -> Result<(), String> {
    let payload = match flow.term(block) {
        Terminator::Return { .. } => flow.term_payload(block),
        Terminator::ReturnVoid => flow.term_payload(block),
        Terminator::Call { call, .. } => Some(*call),
        _ => None,
    };
    if let Some(site) = payload {
        for transfer in transfers_at(transfer_sites, site) {
            let transferred_read = transfer_read(flow, state, site, transfer.target);
            retire_transfer(flow, state, transfer, None, transferred_read);
        }
    }
    Ok(())
}

fn edge_state(
    flow: &Flow,
    relevance: &Relevance,
    transfer_sites: &TransferSites,
    predecessor: BlockId,
    successor: BlockId,
    final_state: &SeatState,
) -> Result<SeatState, String> {
    let mut state = TrackedState::new(final_state.clone());
    if let Terminator::ForTest {
        loop_inst,
        var,
        body,
        ..
    } = flow.term(predecessor)
        && successor == *body
        && relevance.places.contains(var)
    {
        let value = *loop_inst;
        state.current_entry(*var).or_default().insert(value);
        state.uninitialized_remove(var);
        seat_new_home(&mut state, value, *var);
    }

    if let Terminator::Switch {
        match_inst,
        scrutinee,
        arms,
        ..
    } = *flow.term(predecessor)
    {
        let arm = arms
            .as_range()
            .position(|index| BlockId(flow.extra[index]) == successor);
        // Decoding the arm is linear in the arm count; matches without
        // binding tokens (e.g. literal dispatch) have nothing to seat.
        if let Some(arm) = arm
            && !flow.token_places(match_inst).is_empty()
        {
            let view = flow.values().match_view(match_inst);
            let arm_view = view.arms().nth(arm).expect("Flow arm matches TIR payload");
            let has_move_tokens = flow.token_places(match_inst).iter().any(|token| {
                let Place::Token { binding, .. } = flow.place(*token) else {
                    return false;
                };
                arm_view
                    .bindings()
                    .any(|candidate| candidate.id == *binding)
            });
            let tokens: Vec<_> = flow
                .token_places(match_inst)
                .iter()
                .copied()
                .filter(|token| {
                    if !relevance.places.contains(token) {
                        return false;
                    }
                    let Place::Token { binding, .. } = flow.place(*token) else {
                        return false;
                    };
                    arm_view
                        .bindings()
                        .any(|candidate| candidate.id == *binding)
                })
                .collect();
            for token in &tokens {
                let value = place_value(flow.place(*token));
                state.current_entry(*token).or_default().insert(value);
                state.uninitialized_remove(token);
                seat_new_home(&mut state, value, *token);
            }
            if has_move_tokens && !flow.values().is_direct_catch_match(match_inst) {
                retire_value(flow, &mut state, scrutinee);
            }
        }
    }

    for join in flow.joins.iter().filter(|join| join.target == successor) {
        if !relevance.values.contains(&join.result) {
            continue;
        }
        let Some(result_place) = flow.match_result(join.result) else {
            continue;
        };
        let Some(argument) = flow.join_args[join.args.start as usize..join.args.end as usize]
            .iter()
            .find(|argument| argument.source == predecessor)
            .copied()
        else {
            continue;
        };
        let mut generations = value_generations(flow, &state, argument.value);
        generations.insert(join.result);
        state.uninitialized_remove(&result_place);
        state.current_insert(result_place, generations.iter().copied().collect());
        for generation in &generations {
            if *generation == join.result {
                seat_new_home(&mut state, *generation, result_place);
            } else {
                seat_home(&mut state, *generation, result_place);
            }
        }
        for transfer in transfers_at(transfer_sites, join.result) {
            let transferred_read = state
                .read_generations
                .get(&argument.value)
                .filter(|values| values.contains(&transfer.target))
                .map(|_| argument.value);
            if transferred_read.is_some() || generations.contains(&transfer.target) {
                retire_transfer(
                    flow,
                    &mut state,
                    transfer,
                    Some(result_place),
                    transferred_read,
                );
            }
        }
    }
    Ok(state.into_parts().0)
}

fn transfers_at(
    transfer_sites: &TransferSites,
    site: ValueId,
) -> impl Iterator<Item = StorageTransfer> + '_ {
    transfer_sites.get(&site).into_iter().flatten().copied()
}

fn saved_read_outlives_write(flow: &Flow, home: PlaceId, write: ValueId) -> bool {
    let write_order = flow.order_of(write).unwrap_or(0);
    flow.steps.iter().any(|step| {
        if step.facts.read != Some(home) {
            return false;
        }
        let read_order = flow.order_of(step.inst).unwrap_or(0);
        let boundary = if read_order < write_order {
            write_order
        } else if read_order > write_order {
            let Some(next_replacement) = flow
                .steps
                .iter()
                .filter(|candidate| {
                    candidate.facts.write.is_some_and(|write| {
                        write.place == home && write.kind == WriteKind::Replace
                    })
                })
                .filter_map(|candidate| flow.order_of(candidate.inst))
                .filter(|&order| order > read_order)
                .min()
            else {
                return false;
            };
            next_replacement
        } else {
            return false;
        };
        flow.uses_of(step.inst)
            .iter()
            .any(|usage| flow.order_of(usage.user).unwrap_or(0) > boundary)
    })
}

fn initializer_is_view(flow: &Flow, inst: ValueId, tag: TirTag) -> bool {
    let value = match tag {
        TirTag::VarDecl => flow.values().var_decl_view(inst).initializer,
        TirTag::Assign => flow.values().assign_view(inst).value,
        _ => return false,
    };
    flow.step_of(value)
        .is_some_and(|step| step.facts.view.is_some())
}

fn value_generations(flow: &Flow, state: &SeatState, value: ValueId) -> BTreeSet<ValueId> {
    if value.is_param() {
        return BTreeSet::from([value]);
    }
    if flow.values().inst(value).tag == TirTag::FieldAccess {
        return BTreeSet::from([value]);
    }
    if flow
        .step_of(value)
        .is_some_and(|step| step.facts.read.is_some())
    {
        return state
            .read_generations
            .get(&value)
            .cloned()
            .unwrap_or_default();
    }
    BTreeSet::from([value])
}

fn seat_home(state: &mut TrackedState, generation: ValueId, home: PlaceId) {
    let seats = state.seats_entry(generation).or_default();
    seats.remove(&Seat::Value(generation));
    seats.insert(Seat::Home(home));
}

fn seat_new_home(state: &mut TrackedState, generation: ValueId, home: PlaceId) {
    state.seats_insert(generation, BTreeSet::from([Seat::Home(home)]));
}

#[derive(Clone, Copy)]
enum Retirement {
    Displaced,
    Transferred,
}

fn retire_home(
    state: &mut TrackedState,
    generation: ValueId,
    home: PlaceId,
    retirement: Retirement,
) {
    let seats = state.seats_entry(generation).or_default();
    seats.remove(&Seat::Home(home));
    match retirement {
        Retirement::Displaced => {
            seats.insert(Seat::Displaced);
        }
        Retirement::Transferred => {
            seats.remove(&Seat::Value(generation));
            if !seats
                .iter()
                .any(|seat| matches!(seat, Seat::Value(_) | Seat::Home(_) | Seat::Displaced))
            {
                seats.insert(Seat::Transferred);
            }
        }
    }
}

fn remove_current_generations(
    state: &mut TrackedState,
    home: PlaceId,
    generations: &BTreeSet<ValueId>,
) {
    let Some(values) = state.current.get(&home) else {
        return;
    };
    let remaining: BTreeSet<_> = values.difference(generations).copied().collect();
    if remaining.len() == values.len() {
        return;
    }
    if remaining.is_empty() {
        state.current_remove(&home);
        state.uninitialized_insert(home);
    } else {
        state.current_insert(home, remaining);
        state.uninitialized_remove(&home);
    }
}

fn retire_transfer(
    _flow: &Flow,
    state: &mut TrackedState,
    transfer: StorageTransfer,
    preserve: Option<PlaceId>,
    transferred_read: Option<ValueId>,
) {
    // A saved read keeps the generations recorded at its own step. Other
    // transfers retire their target identity. Joined alternatives and other
    // generations sharing those homes remain live with separate obligations.
    let generations = transferred_read
        .filter(|value| {
            state
                .read_generations
                .get(value)
                .is_some_and(|values| values.contains(&transfer.target))
        })
        .map(|value| {
            state
                .read_generations
                .get(&value)
                .cloned()
                .unwrap_or_default()
        })
        .unwrap_or_else(|| BTreeSet::from([transfer.target]));
    for &generation in &generations {
        let seats = state.seats_entry(generation).or_default();
        seats.remove(&Seat::Value(generation));
        seats.retain(|seat| match seat {
            Seat::Home(home) => Some(*home) == preserve,
            _ => true,
        });
        if preserve.is_none()
            || !seats
                .iter()
                .any(|seat| matches!(seat, Seat::Value(_) | Seat::Home(_) | Seat::Displaced))
        {
            seats.insert(Seat::Transferred);
        }
    }
    let sources: Vec<_> = state
        .current
        .iter()
        .filter(|(place, values)| {
            Some(**place) != preserve
                && values
                    .iter()
                    .any(|generation| generations.contains(generation))
        })
        .map(|(place, _)| *place)
        .collect();
    for source in sources {
        remove_current_generations(state, source, &generations);
    }
}

fn retire_value(flow: &Flow, state: &mut TrackedState, value: ValueId) {
    let source = if let Some(index) = value.as_param_index() {
        flow.places.iter().position(
            |place| matches!(place, Place::Param { index: candidate, .. } if *candidate == index),
        )
    } else {
        flow.step_of(value)
            .and_then(|step| step.facts.read)
            .map(|place| place.0 as usize)
            .or_else(|| flow.temp_of(value).map(|place| place.0 as usize))
            .or_else(|| flow.local_of_decl(value).map(|place| place.0 as usize))
    }
    .map(|index| PlaceId(index as u32));
    let generations = value_generations(flow, state, value);
    for &generation in &generations {
        let seats = state.seats_entry(generation).or_default();
        if let Some(source) = source {
            seats.remove(&Seat::Home(source));
        }
        seats.remove(&Seat::Value(generation));
        seats.insert(Seat::Transferred);
    }
    if let Some(source) = source {
        remove_current_generations(state, source, &generations);
    }
}

fn merge(mut left: SeatState, right: SeatState) -> SeatState {
    let left_generations: BTreeSet<_> = left.seats.keys().copied().collect();
    left.uninitialized
        .extend(right.uninitialized.iter().copied());
    for (place, values) in &right.current {
        left.current
            .entry(*place)
            .or_default()
            .extend(values.iter().copied());
    }
    for (value, generations) in &right.read_generations {
        left.read_generations
            .entry(*value)
            .or_default()
            .extend(generations.iter().copied());
    }
    for (generation, seats) in &right.seats {
        left.seats
            .entry(*generation)
            .or_default()
            .extend(seats.iter().copied());
    }
    let generations: BTreeSet<_> = left.seats.keys().copied().collect();
    for generation in generations {
        if !left_generations.contains(&generation) || !right.seats.contains_key(&generation) {
            left.seats
                .entry(generation)
                .or_default()
                .insert(Seat::Uninitialized);
        }
    }
    left.current.retain(|_, values| !values.is_empty());
    left.seats.retain(|_, seats| !seats.is_empty());
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequential_scope_history(
        depth: usize,
        match_branches: bool,
    ) -> (usize, usize, SeatAnalysis, Flow, Vec<ValueId>) {
        let mut pool = crate::types::InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let bool_ty = pool.bool_();
        let void = pool.void();
        let print = pool.intern_str("print");
        let span = crate::span::Span::EMPTY;
        let mut builder = crate::tir::TirBuilder::new(main, vec![], void, span);
        let mut statements = Vec::new();
        let mut declarations = Vec::new();
        for index in 0..depth {
            let name = pool.intern_str(&format!("x{index}"));
            let binding = crate::tir::test_bindings::declare(&mut builder, name, str_ty, false);
            let left = builder.str_const(pool.intern_str("heap payload"), str_ty, span);
            let right = builder.str_const(pool.intern_str("!"), str_ty, span);
            let value = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
            let declaration = builder.var_decl(binding, false, str_ty, value, span);
            let condition = builder.bool_const(true, bool_ty, span);
            let read = builder.var(binding, str_ty, span);
            let call = builder.call(
                crate::declaration::DeclId::NONE,
                print,
                &[read],
                &[crate::tir::ParamMode::Borrow],
                void,
                span,
            );
            let branch = if match_branches {
                builder.match_expr(
                    condition,
                    void,
                    &[
                        crate::tir::TypedMatchArm {
                            span,
                            discriminant: crate::tir::Discriminant::Bool(true),
                            bindings: &[],
                            guards: &[],
                            body: crate::tir::TypedMatchBody::Stmts(&[call]),
                        },
                        crate::tir::TypedMatchArm {
                            span,
                            discriminant: crate::tir::Discriminant::Bool(false),
                            bindings: &[],
                            guards: &[],
                            body: crate::tir::TypedMatchBody::Stmts(&[]),
                        },
                    ],
                    span,
                )
            } else {
                builder.if_stmt(condition, &[call], &[], None, void, span)
            };
            statements.push(declaration);
            statements.push(branch);
            declarations.push(declaration.into());
        }
        let tir = builder.finish(&statements);
        let flow = Flow::build(&tir, &pool);
        let mut cleanup = FunctionSidecar::for_analysis(&flow, &pool).expect("analysis cleanup");
        for &declaration in &declarations {
            let home = flow.local_of_decl(declaration).expect("local home");
            cleanup.drops.push(DropOp {
                position: super::super::DropPosition::AfterStep {
                    inst: statements[statements.len() - 1].into(),
                },
                target: declaration,
                binding: Some(home),
                span,
            });
        }
        cleanup.seal();
        ENTRY_METRICS_ENABLED.with(|enabled| enabled.set(true));
        PEAK_ENTRY_RECORDS.with(|peak| peak.set(0));
        let analysis = SeatAnalysis::analyze(&flow, &cleanup).expect("sequential scope analysis");
        ENTRY_METRICS_ENABLED.with(|enabled| enabled.set(false));
        let peak_entries = PEAK_ENTRY_RECORDS.with(std::cell::Cell::get);
        let records = analysis
            .states
            .iter()
            .map(|states| {
                states.current.entries.len()
                    + states.seats.entries.len()
                    + states.uninitialized.entries.len()
            })
            .sum();
        (records, peak_entries, analysis, flow, declarations)
    }

    #[test]
    fn sequential_scope_histories_stay_sparse_and_preserve_state_at() {
        let (small, small_entries, _, _, _) = sequential_scope_history(6, false);
        let (large, large_entries, analysis, flow, declarations) =
            sequential_scope_history(12, false);
        assert!(
            large <= small * 3,
            "sequential scope history records must stay linear: N=6 {small}, N=12 {large}"
        );
        assert!(
            large_entries <= small_entries * 3,
            "retained entry records must stay linear: N=6 {small_entries}, N=12 {large_entries}"
        );
        for declaration in declarations {
            let block = flow.step_block_of(declaration).expect("declaration block");
            let ordinal = flow
                .block_steps(block)
                .iter()
                .position(|step| step.inst == declaration)
                .expect("declaration step") as u32;
            let home = flow.local_of_decl(declaration).expect("local home");
            let before = FirePoint { block, ordinal };
            let after = FirePoint {
                block,
                ordinal: ordinal + 1,
            };
            assert!(
                analysis
                    .state_at(before)
                    .unwrap()
                    .uninitialized_contains(&home)
            );
            let generations = analysis.current_generations_at(after, home).unwrap();
            assert!(generations.contains(&declaration), "{generations:?}");
        }
    }

    #[test]
    fn acyclic_match_histories_stay_sparse() {
        let (small, small_entries, _, _, _) = sequential_scope_history(6, true);
        let (large, large_entries, _, _, _) = sequential_scope_history(12, true);
        assert!(
            large <= small * 3,
            "acyclic match history records must stay linear: N=6 {small}, N=12 {large}"
        );
        assert!(
            large_entries <= small_entries * 3,
            "acyclic match retained entries must stay linear: N=6 {small_entries}, N=12 {large_entries}"
        );
    }

    #[test]
    fn loops_with_matches_keep_iterative_cleanup_state() {
        let mut pool = crate::types::InternPool::new();
        let main = pool.intern_str("main");
        let str_ty = pool.str_();
        let bool_ty = pool.bool_();
        let void = pool.void();
        let span = crate::span::Span::EMPTY;
        let mut builder = crate::tir::TirBuilder::new(main, vec![], void, span);
        let binding =
            crate::tir::test_bindings::declare(&mut builder, pool.intern_str("x"), str_ty, false);
        let left = builder.str_const(pool.intern_str("heap payload"), str_ty, span);
        let right = builder.str_const(pool.intern_str("!"), str_ty, span);
        let value = builder.binary(TirTag::StrConcat, str_ty, left, right, span);
        let declaration = builder.var_decl(binding, false, str_ty, value, span);
        let condition = builder.bool_const(true, bool_ty, span);
        let read = builder.var(binding, str_ty, span);
        let call = builder.call(
            crate::declaration::DeclId::NONE,
            pool.intern_str("print"),
            &[read],
            &[crate::tir::ParamMode::Borrow],
            void,
            span,
        );
        let match_inst = builder.match_expr(
            condition,
            void,
            &[
                crate::tir::TypedMatchArm {
                    span,
                    discriminant: crate::tir::Discriminant::Bool(true),
                    bindings: &[],
                    guards: &[],
                    body: crate::tir::TypedMatchBody::Stmts(&[call]),
                },
                crate::tir::TypedMatchArm {
                    span,
                    discriminant: crate::tir::Discriminant::Bool(false),
                    bindings: &[],
                    guards: &[],
                    body: crate::tir::TypedMatchBody::Stmts(&[]),
                },
            ],
            span,
        );
        let loop_condition = builder.bool_const(true, bool_ty, span);
        let loop_inst = builder.while_loop(loop_condition, &[match_inst], void, span);
        let tir = builder.finish(&[declaration, loop_inst]);
        let flow = Flow::build(&tir, &pool);
        let home = flow.local_of_decl(declaration).expect("local home");
        let mut cleanup = FunctionSidecar::for_analysis(&flow, &pool).expect("analysis cleanup");
        cleanup.drops.push(DropOp {
            position: super::super::DropPosition::AfterStep {
                inst: loop_inst.into(),
            },
            target: declaration.into(),
            binding: Some(home),
            span,
        });
        cleanup.seal();
        let analysis = SeatAnalysis::analyze(&flow, &cleanup).expect("loop match analysis");
        let block = flow.term_block_of(loop_inst).expect("loop block");
        let point = FirePoint {
            block,
            ordinal: flow.block_steps(block).len() as u32,
        };
        let generations = analysis.current_generations_at(point, home).unwrap();
        assert!(generations.contains(&declaration.into()), "{generations:?}");
    }

    #[test]
    fn transfer_sites_preserve_record_order() {
        let site = ValueId::from_raw(1);
        let other = ValueId::from_raw(2);
        let transfer = |site, target| StorageTransfer {
            source: PlaceId(0),
            target: ValueId::from_raw(target),
            site,
        };
        let records = [transfer(site, 10), transfer(other, 11), transfer(site, 12)];
        let mut sites = TransferSites::new();
        for &record in &records {
            sites.entry(record.site).or_default().push(record);
        }
        let selected: Vec<_> = transfers_at(&sites, site).collect();
        assert_eq!(selected, [records[0], records[2]]);
        assert!(transfers_at(&sites, ValueId::from_raw(3)).next().is_none());
    }

    #[test]
    fn transfer_site_lookup_scaling_is_not_quadratic() {
        if cfg!(debug_assertions) {
            return;
        }
        fn median_lookup_time(count: usize) -> std::time::Duration {
            let mut sites = TransferSites::new();
            for index in 1..=count {
                let site = ValueId::from_raw(index as u32);
                sites.entry(site).or_default().push(StorageTransfer {
                    source: PlaceId(0),
                    target: site,
                    site,
                });
            }
            let keys: Vec<_> = sites.keys().copied().collect();
            for &site in &keys {
                std::hint::black_box(transfers_at(&sites, site).count());
            }
            let mut samples = Vec::new();
            for _ in 0..5 {
                let started = std::time::Instant::now();
                for &site in &keys {
                    std::hint::black_box(transfers_at(&sites, site).count());
                }
                samples.push(started.elapsed());
            }
            samples.sort_unstable();
            samples[2]
        }

        let small = median_lookup_time(500);
        let large = median_lookup_time(8_000);
        println!(
            "transfer lookups: N=500 {:?}; N=8000 {:?}; ratio {:.2}",
            small,
            large,
            large.as_secs_f64() / small.as_secs_f64()
        );
        assert!(
            large.as_secs_f64() <= small.as_secs_f64() * 24.0,
            "16x transfer sites took {small:.3?} -> {large:.3?}; lookup remains quadratic"
        );
    }
}
