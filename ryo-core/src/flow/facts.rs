use std::ops::Range;

use super::{Flow, Place, PlaceId, StepFacts, ValueId};
use crate::extra::ExtraRange;
use crate::tir::{ParamMode, TirTag};

impl Flow {
    pub(super) fn rebuild_step_facts(&mut self) -> Result<(), String> {
        let views = self.view_places()?;
        for index in 0..self.steps.len() {
            let value = self.steps[index].inst;
            if self.values.get(value).is_none() {
                return Err(format!("Flow value {value:?} has no operation"));
            }
            let read = self.operation_read_place(value);
            let write = self.operation_write(value)?;
            let view = views[value.index()];
            let mutations = self.rebuild_mutations(index)?;
            self.steps[index].facts = StepFacts {
                read,
                write,
                mutations,
                view,
            };
        }
        Ok(())
    }

    fn view_places(&self) -> Result<Vec<Option<PlaceId>>, String> {
        let mut views = vec![None; self.values.instructions.len()];
        for (index, place) in self.places.iter().enumerate() {
            let Place::View { producer, .. } = place else {
                continue;
            };
            let slot = views
                .get_mut(producer.index())
                .ok_or_else(|| format!("Flow value {producer:?} has no operation"))?;
            if slot.replace(PlaceId(index as u32)).is_some() {
                return Err(format!("Flow value {producer:?} has multiple view places"));
            }
        }
        Ok(views)
    }

    fn rebuild_mutations(&mut self, step: usize) -> Result<Option<ExtraRange>, String> {
        let value = self.steps[step].inst;
        if self.values.inst(value).tag != TirTag::Call {
            return Ok(None);
        }
        let previous = self.steps[step].facts.mutations;
        let call = self.values.try_call_view(value)?;
        let inout_count = call
            .modes
            .iter()
            .filter(|mode| *mode == ParamMode::Inout)
            .count();
        let Some(range) = previous else {
            if inout_count != 0 {
                return Err(format!(
                    "Flow call {value:?} mutation places do not match required argument storage"
                ));
            }
            return Ok(None);
        };
        let extra_range = range
            .try_as_range()
            .ok_or_else(|| format!("Flow call {value:?} mutation range overflows"))?;
        let target_len = self
            .extra
            .get(extra_range.clone())
            .ok_or_else(|| format!("Flow call {value:?} mutation range is out of bounds"))?
            .len();
        let push = range.len as usize > inout_count;
        let required_count = call
            .args
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                call.modes.get(*index) == Some(ParamMode::Inout) || (push && *index == 0)
            })
            .count();
        if required_count != target_len {
            return Err(format!(
                "Flow call {value:?} mutation places do not match required argument storage"
            ));
        }
        let mut places = Vec::with_capacity(target_len);
        for (index, arg) in call.args.iter().enumerate() {
            if call.modes.get(index) == Some(ParamMode::Inout) || (push && index == 0) {
                let place = self.view_base_place(&self.values, arg).ok_or_else(|| {
                    format!(
                        "Flow call argument {:?} has no Flow place for required mutation",
                        arg.source()
                    )
                })?;
                places.push(place.0);
            }
        }
        let target = self
            .extra
            .get_mut(extra_range)
            .ok_or_else(|| format!("Flow call {value:?} mutation range is out of bounds"))?;
        target.copy_from_slice(&places);
        Ok(Some(range))
    }

    pub(super) fn rebuild_place_writes(&mut self) -> Result<(), String> {
        let mut writes = Vec::new();
        for step in &self.steps {
            let Some(write) = step.facts.write else {
                continue;
            };
            if write.place.0 as usize >= self.places.len() {
                return Err(format!(
                    "Flow step {:?} writes an out-of-bounds place",
                    step.inst
                ));
            }
            let order = self
                .order_of(step.inst)
                .ok_or_else(|| format!("Flow write {:?} has no emission order", step.inst))?;
            writes.push((write.place, step.inst, order));
        }
        for (index, place) in self.places.iter().enumerate() {
            let Place::LoopVar { loop_inst, .. } = place else {
                continue;
            };
            let order = self
                .order_of(*loop_inst)
                .ok_or_else(|| format!("Flow write {loop_inst:?} has no emission order"))?;
            writes.push((PlaceId(index as u32), *loop_inst, order));
        }
        writes.sort_by_key(|(_, _, order)| *order);
        let (ranges, list) = Self::flatten_writes(self.places.len(), &writes);
        self.place_write_ranges = ranges;
        self.place_write_list = list;
        Ok(())
    }

    fn flatten_writes(
        place_count: usize,
        writes: &[(PlaceId, ValueId, u32)],
    ) -> (Vec<Range<u32>>, Vec<ValueId>) {
        if writes.is_empty() {
            return (vec![0..0; place_count], Vec::new());
        }
        let mut ranges = vec![0..0; place_count];
        let mut list = Vec::with_capacity(writes.len());
        let mut bucket = vec![0u32; place_count];
        for (place, _, _) in writes {
            bucket[place.0 as usize] += 1;
        }
        let mut offset = 0u32;
        for (index, count) in bucket.iter_mut().enumerate() {
            let len = *count;
            ranges[index] = offset..offset + len;
            *count = offset;
            offset += len;
        }
        list.resize(writes.len(), ValueId::from_raw(1));
        for (place, value, _) in writes {
            let slot = bucket[place.0 as usize];
            bucket[place.0 as usize] += 1;
            list[slot as usize] = *value;
        }
        (ranges, list)
    }
}
