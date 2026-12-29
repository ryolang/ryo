use super::cleanup::ReleaseStorage;
use super::fire_points::FirePoint;
use super::{BlockId, DropOp, Flow, Place, PlaceId, Terminator, ValueId, WriteKind};
use crate::ownership::{FunctionSidecar, StorageTransfer};
use crate::tir::TirTag;
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map};
use std::ops::Deref;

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
}

/// Storage visible at each step boundary, recorded only for keys changed by
/// that step. Terminator writes replace the final step's entries at the same
/// ordinal. Read-generation history remains in the working `SeatState`, where
/// later steps consume it.
#[derive(Debug, Default)]
struct BlockStates {
    len: u32,
    current: StateHistory<PlaceId, Option<BTreeSet<ValueId>>>,
    seats: StateHistory<ValueId, Option<BTreeSet<Seat>>>,
    uninitialized: StateHistory<PlaceId, bool>,
}

impl BlockStates {
    fn new(state: &SeatState, len: usize) -> Self {
        let mut states = Self {
            len: len as u32,
            ..Self::default()
        };
        for (&place, values) in &state.current {
            states.current.record(0, place, Some(values.clone()));
        }
        for (&value, seats) in &state.seats {
            states.seats.record(0, value, Some(seats.clone()));
        }
        for &place in &state.uninitialized {
            states.uninitialized.record(0, place, true);
        }
        states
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

struct TrackedState {
    state: SeatState,
    touched: TouchedKeys,
}

impl TrackedState {
    fn new(state: SeatState) -> Self {
        Self {
            state,
            touched: TouchedKeys::default(),
        }
    }

    fn record(&mut self, states: &mut BlockStates, ordinal: u32) {
        let touched = std::mem::take(&mut self.touched);
        states.record(ordinal, &self.state, &touched);
    }

    fn into_inner(self) -> SeatState {
        self.state
    }

    fn current_entry(
        &mut self,
        place: PlaceId,
    ) -> btree_map::Entry<'_, PlaceId, BTreeSet<ValueId>> {
        self.touched.current.insert(place);
        self.state.current.entry(place)
    }

    fn current_insert(&mut self, place: PlaceId, values: BTreeSet<ValueId>) {
        self.touched.current.insert(place);
        self.state.current.insert(place, values);
    }

    fn current_remove(&mut self, place: &PlaceId) -> Option<BTreeSet<ValueId>> {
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
        self.touched.seats.insert(value);
        self.state.seats.entry(value)
    }

    fn seats_insert(&mut self, value: ValueId, seats: BTreeSet<Seat>) {
        self.touched.seats.insert(value);
        self.state.seats.insert(value, seats);
    }

    fn uninitialized_insert(&mut self, place: PlaceId) {
        self.touched.uninitialized.insert(place);
        self.state.uninitialized.insert(place);
    }

    fn uninitialized_remove(&mut self, place: &PlaceId) {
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
    ordinal: u32,
}

impl StateAt<'_> {
    fn current(&self, place: &PlaceId) -> Option<&BTreeSet<ValueId>> {
        self.states
            .current
            .at(place, self.ordinal)
            .and_then(Option::as_ref)
    }

    fn seats(&self, value: &ValueId) -> Option<&BTreeSet<Seat>> {
        self.states
            .seats
            .at(value, self.ordinal)
            .and_then(Option::as_ref)
    }

    fn uninitialized_contains(&self, place: &PlaceId) -> bool {
        self.states
            .uninitialized
            .at(place, self.ordinal)
            .copied()
            .unwrap_or(false)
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
        let mut entries: Vec<Option<SeatState>> = vec![None; flow.blocks.len()];
        entries[flow.entry.0 as usize] = Some(initial.clone());
        let mut states = (0..flow.blocks.len())
            .map(|_| BlockStates::default())
            .collect::<Vec<_>>();
        let mut pending = VecDeque::from([flow.entry]);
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
            let entry = entries[block.0 as usize]
                .clone()
                .expect("scheduled block has an entry state");
            let (block_states, final_state) =
                simulate_block(flow, cleanup, &relevance, &transfer_sites, block, entry)?;
            states[block.0 as usize] = block_states;
            for &successor in flow.successors(block) {
                let edge = edge_state(
                    flow,
                    &relevance,
                    &transfer_sites,
                    block,
                    successor,
                    &final_state,
                )?;
                let slot = &mut entries[successor.0 as usize];
                let (next, changed) = match slot.take() {
                    Some(previous) => {
                        let next = merge(previous.clone(), edge);
                        let changed = next != previous;
                        (next, changed)
                    }
                    None => (edge, true),
                };
                *slot = Some(next);
                if changed {
                    joins = joins.saturating_add(1);
                    if joins > join_limit {
                        return Err("cleanup seat analysis did not converge".into());
                    }
                    pending.push_back(successor);
                }
            }
        }

        for (index, block_states) in states.iter_mut().enumerate() {
            if block_states.len == 0 {
                *block_states =
                    BlockStates::new(&initial, flow.block_steps(BlockId(index as u32)).len() + 1);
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
            known_targets,
            value_homes,
            unreachable_blocks,
            associations,
        })
    }

    fn state_at(&self, point: FirePoint) -> Result<StateAt<'_>, String> {
        let states = self
            .states
            .get(point.block.0 as usize)
            .ok_or_else(|| format!("invalid cleanup firing point {point:?}"))?;
        if point.ordinal >= states.len {
            return Err(format!("invalid cleanup firing point {point:?}"));
        }
        Ok(StateAt {
            states,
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
    state: SeatState,
) -> Result<(BlockStates, SeatState), String> {
    let steps = flow.block_steps(block);
    let mut state = TrackedState::new(state);
    let mut states = BlockStates::new(&state, steps.len() + 1);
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
    Ok((states, state.into_inner()))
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
        let destination_value = place_value(flow.place(write.place));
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
        if let Some(arm) = arm {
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
    Ok(state.into_inner())
}

fn transfers_at(
    transfer_sites: &TransferSites,
    site: ValueId,
) -> impl Iterator<Item = StorageTransfer> + '_ {
    transfer_sites.get(&site).into_iter().flatten().copied()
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
